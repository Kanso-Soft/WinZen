; WinZen NSIS installer hooks
; Ensures graceful process termination before upgrade, desktop shortcut creation,
; and complete cleanup upon uninstallation.

!define MUI_FINISHPAGE_SHOWREADME_CHECKED

!macro NSIS_HOOK_POSTINSTALL
  Call CreateOrUpdateDesktopShortcut
  ; Explicitly bind desktop shortcut to PE executable icon index 0 to eliminate AppData icon drift
  ${If} ${FileExists} "$INSTDIR\${MAINBINARYNAME}.exe"
    CreateShortcut "$DESKTOP\WinZen.lnk" "$INSTDIR\${MAINBINARYNAME}.exe" "" "$INSTDIR\${MAINBINARYNAME}.exe" 0
    !insertmacro SetLnkAppUserModelId "$DESKTOP\WinZen.lnk"
  ${EndIf}
!macroend

!macro NSIS_HOOK_POSTUNINSTALL
  ; Preserve user autostart and shortcuts across in-place upgrades ($UpdateMode = 1)
  ${If} $UpdateMode <> 1
    nsExec::ExecToLog 'schtasks /delete /tn "WinZen_Autostart" /f'
    Pop $0
    Delete "$DESKTOP\WinZen.lnk"
    Delete "$SMPROGRAMS\WinZen.lnk"
  ${EndIf}
!macroend
