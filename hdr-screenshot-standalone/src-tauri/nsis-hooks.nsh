; NanaShot NSIS hooks. Tauri 2 runs these macros from its generated installer.nsi.
; Logs default to $INSTDIR\logs (release, exe-relative); delete them with a normal
; uninstall so the app data directory is not left behind. A user-chosen custom log
; directory is outside $INSTDIR and is intentionally left alone.
!macro NSIS_HOOK_PREUNINSTALL
  RMDir /r "$INSTDIR\logs"
!macroend
