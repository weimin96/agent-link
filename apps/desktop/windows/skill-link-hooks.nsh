; Display-only branding for Tauri 2.13.1. The pinned template defines
; PRODUCTNAME, UNINSTKEY and MANUPRODUCTKEY later, and continues to use
; DevBridge for existing installation and upgrade identity.
!include "${TAURIDIR}\windows\agentlink-shortcuts.nsh"
!include "${TAURIDIR}\windows\canonical-sidecars.nsh"
; Use the same alpha-correct ICO as the embedded Windows application.
!define MUI_ICON "${TAURIDIR}\icons\icon.ico"
!define MUI_UNICON "${TAURIDIR}\icons\icon.ico"
Caption "AgentLink Setup"
UninstallCaption "AgentLink Uninstall"
!define MUI_WELCOMEPAGE_TITLE "Welcome to AgentLink Setup"
!define MUI_WELCOMEPAGE_TEXT "This wizard installs or updates AgentLink in the existing compatible installation location.$\r$\n$\r$\nClick Next to continue."

!macro NSIS_HOOK_PREFINISHPAGE
  !insertmacro AgentLinkShortcutFunctions
  !insertmacro AgentLinkCanonicalSidecarFunctions
  !undef MUI_FINISHPAGE_SHOWREADME_FUNCTION
  !define MUI_FINISHPAGE_SHOWREADME_FUNCTION AgentLinkCreateDesktopShortcut
  !define MUI_FINISHPAGE_TITLE "AgentLink Setup complete"
  !define MUI_FINISHPAGE_TEXT "AgentLink has been installed. Click Finish to close Setup."
  !define MUI_FINISHPAGE_RUN_TEXT "Run AgentLink"
!macroend

; Suppress creation of NEW old-brand links by the pinned upstream
; shortcuts.nsh. Its old-executable retargeting still runs, preserving user
; metadata. The original flags are restored immediately after both default
; shortcut calls; in particular all prior WiX upgrade work remains intact.
!macro NSIS_HOOK_PREINSTALL
  Call AgentLinkRemoveRetiredSidecars
  StrCpy $AgentLinkSavedNoShortcut $NoShortcutMode
  StrCpy $AgentLinkSavedWixKey $WixUninstallKey
  StrCpy $NoShortcutMode 1
  StrCpy $WixUninstallKey ""
!macroend

!macro NSIS_HOOK_POSTINSTALL
  StrCpy $NoShortcutMode $AgentLinkSavedNoShortcut
  StrCpy $WixUninstallKey $AgentLinkSavedWixKey
  !if "${INSTALLMODE}" == "currentUser"
    WriteRegStr SHCTX "${UNINSTKEY}" "DisplayName" "AgentLink"
  !endif
  !insertmacro MUI_STARTMENU_WRITE_BEGIN Application
    Call AgentLinkCreateStartMenuShortcuts
  !insertmacro MUI_STARTMENU_WRITE_END
  ${If} $PassiveMode = 1
  ${OrIf} ${Silent}
    Call AgentLinkCreateDesktopShortcut
  ${Else}
    ; Migrate an existing desktop shortcut without creating a new one
    ; before the user chooses the finish-page option.
    StrCpy $AgentLinkCreateShortcut 0
    !insertmacro AgentLinkEnsureShortcut "$DESKTOP\${PRODUCTNAME}.lnk" "$DESKTOP\AgentLink.lnk" "AgentLinkDesktopShortcut"
  ${EndIf}
!macroend

; Pinned Tauri currentUser installer. Updaters use /UPDATE and upgrades that
; replace in place do not run this hook. Skip passive/silent invocations,
; including old installer-driven uninstall paths that are ambiguous.
!macro NSIS_HOOK_PREUNINSTALL
  ${If} $UpdateMode <> 1
    Call un.AgentLinkReadShortcutReceipts
  ${EndIf}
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
  ; Tauri's remaining three legacy shortcut removals must also leave
  ; custom actions/icons/targets alone. All installer and own receipt
  ; functions have already expanded the original target-check macro.
  !include "${TAURIDIR}\windows\agentlink-legacy-uninstall-guard.nsh"
!macroend


; Use the captured ownership records only once Tauri's uninstall section
; has completed. Silent genuine uninstalls also clean managed shortcuts;
; /UPDATE never removes the canonical links or the receipts.
!macro NSIS_HOOK_POSTUNINSTALL
  ${If} $UpdateMode <> 1
    Call un.AgentLinkRemoveShortcutReceipts
  ${EndIf}
!macroend
