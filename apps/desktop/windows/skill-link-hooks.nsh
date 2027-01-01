; Display-only branding for Tauri 2.13.1. The pinned template defines
; PRODUCTNAME, UNINSTKEY and MANUPRODUCTKEY later, and continues to use
; DevBridge for existing installation, shortcuts and upgrade identity.
Caption "AgentLink Setup"
UninstallCaption "AgentLink Uninstall"
!define MUI_WELCOMEPAGE_TITLE "Welcome to AgentLink Setup"
!define MUI_WELCOMEPAGE_TEXT "This wizard installs or updates AgentLink in the existing compatible installation location.$\r$\n$\r$\nClick Next to continue."

!macro NSIS_HOOK_PREFINISHPAGE
  !define MUI_FINISHPAGE_TITLE "AgentLink Setup complete"
  !define MUI_FINISHPAGE_TEXT "AgentLink has been installed. Click Finish to close Setup."
  !define MUI_FINISHPAGE_RUN_TEXT "Run AgentLink"
!macroend

; Only the human-readable Apps & Features value changes. The existing
; registry key, install location, uninstall executable, and shortcuts stay.
!macro NSIS_HOOK_POSTINSTALL
  !if "${INSTALLMODE}" == "currentUser"
    WriteRegStr SHCTX "${UNINSTKEY}" "DisplayName" "AgentLink"
  !endif
!macroend

; Pinned Tauri currentUser installer. Updaters use /UPDATE and upgrades that
; replace in place do not run this hook. Skip passive/silent invocations,
; including old installer-driven uninstall paths that are ambiguous.
!macro NSIS_HOOK_PREUNINSTALL
  !if "${INSTALLMODE}" == "currentUser"
    ${If} $UpdateMode <> 1
    ${AndIf} $PassiveMode <> 1
      ${IfNot} ${Silent}
        ${If} ${FileExists} "$INSTDIR\${MAINBINARYNAME}.exe"
          !insertmacro CheckIfAppIsRunning "$INSTDIR\${MAINBINARYNAME}.exe" "${PRODUCTNAME}"
          Push $9
          ExecWait '"$INSTDIR\${MAINBINARYNAME}.exe" --remove-agentlink-skill-link' $9
          ${If} $9 != 0
            DetailPrint "Skill link cleanup skipped: no verified managed link."
          ${EndIf}
          Pop $9
          ClearErrors
        ${EndIf}
      ${EndIf}
    ${EndIf}
  !endif
!macroend
