; Runs before the first page. The function is in installer-english.nsh.
!define MUI_CUSTOMFUNCTION_GUIINIT ShellXDrivePreselectUpdate

; Tauri invokes this macro before it closes a running app and writes the first file.
!macro NSIS_HOOK_PREINSTALL
  ; With a window, a page says that a newer version is installed and asks what to do.
  ; A silent or passive run asks nobody, so it does not put an older version over a
  ; newer one. 1638 is the number that Windows Installer returns for this.
  ${If} ${Silent}
  ${OrIf} $PassiveMode = 1
    ReadRegStr $R0 SHCTX "${UNINSTKEY}" "DisplayVersion"
    ${If} $R0 != ""
      nsis_tauri_utils::SemverCompare "${VERSION}" $R0
      Pop $R0
      ${If} $R0 = -1
        SetErrorLevel 1638
        Abort "$(silentDowngrades)"
      ${EndIf}
    ${EndIf}
  ${EndIf}

  ; An installed version that cannot start, as 0.1.15 on a PC without the Visual C++
  ; runtime, stands still behind the error box of Windows. Tauri's check for a running
  ; app cannot close it and stops the installation, so it is ended here.
  ; An app that works holds its lock file open in every Windows session. The installer
  ; takes the lock itself and keeps it until the program is ended. If it cannot have it,
  ; an app is at work, and nothing is ended. No app can start in between.
  StrCpy $R1 "$LOCALAPPDATA\ShellX\Drive Desktop\data\.shellx-drive-private"
  StrCpy $R2 "$R1\desktop-instance-v1.lock"
  StrCpy $R3 4 ; open it, or make it
  ${IfNot} ${FileExists} "$R1\*.*"
    ; The app never came as far as making this folder. It has access rights that only
    ; the app gives, so the program file is taken instead. Then nobody can start it.
    StrCpy $R2 "$INSTDIR\${MAINBINARYNAME}.exe"
    StrCpy $R3 3 ; open it
  ${EndIf}
  ; To read, shared with nobody, and no link is followed.
  System::Call 'kernel32::CreateFileW(w R2, i 0x80000000, i 0, p 0, i R3, i 0x00200000, p 0) p .R0'
  ${If} $R0 <> -1
    ; An app that made the folder just now is at work, too.
    ${If} $R3 = 4
    ${OrIfNot} ${FileExists} "$R1\*.*"
      nsis_tauri_utils::KillProcessCurrentUser "${MAINBINARYNAME}.exe"
      Pop $R1
      ${If} $R1 = 0
        ; Windows lets go of the file a moment later.
        Sleep 500
      ${EndIf}
    ${EndIf}
    System::Call 'kernel32::CloseHandle(p R0)'
  ${EndIf}
!macroend

; Tauri invokes this macro before it removes installed files, registry values,
; or shortcuts. Keep the installed executable available until it confirms that
; every server was removed in the app and no Drive credential remains.
!macro NSIS_HOOK_PREUNINSTALL
  ; Tauri also invokes this hook while replacing an older installation.  In
  ; that path its generated uninstaller has already parsed /UPDATE into
  ; $UpdateMode, and credentials must remain available to the replacement.
  ; Only a true uninstall checks that every server was removed.
  StrCmp $UpdateMode 1 shellx_drive_credential_cleanup_done

  ClearErrors
  ExecWait '"$INSTDIR\shellx-drive-desktop.exe" --uninstall-cleanup' $0
  IfErrors shellx_drive_credential_cleanup_failed
  StrCmp $0 0 shellx_drive_credential_cleanup_done shellx_drive_credential_cleanup_failed

  shellx_drive_credential_cleanup_failed:
    ; A silent uninstall (/S) has nobody to answer: /SD dismisses the box, and
    ; the error level tells the caller that nothing was removed.
    MessageBox MB_ICONSTOP|MB_OK "Uninstall was cancelled. Open ShellX Drive and choose Remove server for each server, close the app, then retry. Synced files are kept." /SD IDOK
    SetErrorLevel 2
    Abort

  shellx_drive_credential_cleanup_done:
!macroend
