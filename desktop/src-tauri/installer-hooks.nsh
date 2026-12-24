; Runs before the first page. The function is in installer-english.nsh.
!define MUI_CUSTOMFUNCTION_GUIINIT ShellXDrivePreselectUpdate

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
