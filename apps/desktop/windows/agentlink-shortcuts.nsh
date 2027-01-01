; The pinned Tauri 2.13.1 template includes installer hooks before its
; product defines and ShellLink helpers. Expand these macros only after
; those definitions are available. PRODUCTNAME, registry keys, installed
; executable, AppUserModelID and directory remain unchanged.
Var AgentLinkSavedNoShortcut
Var AgentLinkSavedWixKey
Var AgentLinkCreateShortcut
Var AgentLinkShortcutMatches
Var AgentLinkShortcutTimeHigh
Var AgentLinkShortcutTimeLow
Var AgentLinkDesktopPath
Var AgentLinkDesktopHigh
Var AgentLinkDesktopLow
Var AgentLinkMenuPath
Var AgentLinkMenuHigh
Var AgentLinkMenuLow
Var AgentLinkFolderPath
Var AgentLinkFolderHigh
Var AgentLinkFolderLow
Var AgentLinkOriginalMenuFolder
Var AgentLinkLegacyPath

; Retain a conservative ownership receipt in the existing product key.
; A user-created collision is never adopted. A modified or retargeted
; shortcut is left alone on uninstall.
!macro AgentLinkRecordShortcut path receipt
  ClearErrors
  GetFileTime "${path}" $AgentLinkShortcutTimeHigh $AgentLinkShortcutTimeLow
  ${IfNot} ${Errors}
    WriteRegStr SHCTX "${MANUPRODUCTKEY}" "${receipt}Path" "${path}"
    WriteRegStr SHCTX "${MANUPRODUCTKEY}" "${receipt}High" "$AgentLinkShortcutTimeHigh"
    WriteRegStr SHCTX "${MANUPRODUCTKEY}" "${receipt}Low" "$AgentLinkShortcutTimeLow"
  ${EndIf}
  ClearErrors
!macroend


; An exact target alone is insufficient for migrating a user-customized
; launch action. Check the normal, argument-free legacy shortcut and
; retain custom arguments / icons in their original link name.
!macro AgentLinkIsDefaultLegacyShortcut path
  !insertmacro IsShortcutTarget "${path}" "$INSTDIR\${MAINBINARYNAME}.exe"
  Pop $AgentLinkShortcutMatches
  ${If} $AgentLinkShortcutMatches = 1
    StrCpy $AgentLinkShortcutMatches 0
    !insertmacro ComHlpr_CreateInProcInstance ${CLSID_ShellLink} ${IID_IShellLink} r0 ""
    ${If} $0 P<> 0
      ${IUnknown::QueryInterface} $0 '("${IID_IPersistFile}",.r1)'
      ${If} $1 P<> 0
        Push "${path}"
        ${IPersistFile::Load} $1 '(s, ${STGM_READ})i.r3'
        ${If} $3 >= 0
          ${IShellLink::GetArguments} $0 '(.r2, ${NSIS_MAX_STRLEN})i.r3'
          ${If} $3 >= 0
          ${AndIf} $2 == ""
            ${IShellLink::GetIconLocation} $0 '(.r2, ${NSIS_MAX_STRLEN}, .r4)i.r3'
            ${If} $3 >= 0
            ${AndIf} $4 = 0
              ${If} $2 == ""
              ${OrIf} $2 == "$INSTDIR\${MAINBINARYNAME}.exe"
                ${IShellLink::GetDescription} $0 '(.r2, ${NSIS_MAX_STRLEN})i.r3'
                ${If} $3 >= 0
                ${AndIf} $2 == ""
                  ${IShellLink::GetHotkey} $0 '(.r4)i.r3'
                  ${If} $3 >= 0
                  ${AndIf} $4 = 0
                    StrCpy $AgentLinkShortcutMatches 1
                  ${EndIf}
                ${EndIf}
              ${EndIf}
            ${EndIf}
          ${EndIf}
        ${EndIf}
        ${IUnknown::Release} $1 ""
      ${EndIf}
      ${IUnknown::Release} $0 ""
    ${EndIf}
  ${EndIf}
!macroend

!macro AgentLinkEnsureShortcut oldPath newPath receipt
  ${IfNot} ${FileExists} "${newPath}"
    ; Rename only the legacy product shortcut that the pinned Tauri
    ; installer identifies by the exact installed executable. Preserve
    ; link metadata (arguments, AppUserModelID, icon, pins) on migration.
    ${If} ${FileExists} "${oldPath}"
      !insertmacro AgentLinkIsDefaultLegacyShortcut "${oldPath}"
      ${If} $AgentLinkShortcutMatches = 1
        ClearErrors
        ; NSIS Rename fails rather than overwriting an existing destination.
        Rename "${oldPath}" "${newPath}"
        ${IfNot} ${Errors}
          !insertmacro AgentLinkRecordShortcut "${newPath}" "${receipt}"
        ${EndIf}
      ${EndIf}
    ${EndIf}

    ; New links are only made when allowed by the original install flags.
    ; Stage in NSIS's private plugin directory and use non-clobber Rename;
    ; even a concurrent destination collision is preserved.
    ${IfNot} ${FileExists} "${newPath}"
    ${AndIf} $AgentLinkCreateShortcut = 1
      InitPluginsDir
      Delete "$PLUGINSDIR\AgentLinkShortcut.lnk"
      SetOutPath "$INSTDIR"
      ClearErrors
      CreateShortCut "$PLUGINSDIR\AgentLinkShortcut.lnk" "$INSTDIR\${MAINBINARYNAME}.exe" "" "$INSTDIR\${MAINBINARYNAME}.exe" 0
      ${IfNot} ${Errors}
        !insertmacro SetLnkAppUserModelId "$PLUGINSDIR\AgentLinkShortcut.lnk"
        ClearErrors
        Rename "$PLUGINSDIR\AgentLinkShortcut.lnk" "${newPath}"
        ${IfNot} ${Errors}
          !insertmacro IsShortcutTarget "${newPath}" "$INSTDIR\${MAINBINARYNAME}.exe"
          Pop $AgentLinkShortcutMatches
          ${If} $AgentLinkShortcutMatches = 1
            !insertmacro AgentLinkRecordShortcut "${newPath}" "${receipt}"
          ${EndIf}
        ${EndIf}
      ${EndIf}
      Delete "$PLUGINSDIR\AgentLinkShortcut.lnk"
    ${EndIf}
  ${EndIf}
  ClearErrors
!macroend

; Capture the receipt before Tauri can remove the registry key (including
; its optional Delete app data action). Do not remove any link until the
; existing uninstall section has completed.
!macro AgentLinkReadReceipt receipt path high low
  ReadRegStr ${path} SHCTX "${MANUPRODUCTKEY}" "${receipt}Path"
  ReadRegStr ${high} SHCTX "${MANUPRODUCTKEY}" "${receipt}High"
  ReadRegStr ${low} SHCTX "${MANUPRODUCTKEY}" "${receipt}Low"
  ClearErrors
!macroend

!macro AgentLinkDeleteOwnedShortcut expected path high low receipt
  ${If} ${path} == "${expected}"
  ${AndIf} ${high} != ""
  ${AndIf} ${low} != ""
  ${AndIf} ${FileExists} "${expected}"
    ClearErrors
    GetFileTime "${expected}" $AgentLinkShortcutTimeHigh $AgentLinkShortcutTimeLow
    ${IfNot} ${Errors}
    ${AndIf} $AgentLinkShortcutTimeHigh == ${high}
    ${AndIf} $AgentLinkShortcutTimeLow == ${low}
      !insertmacro IsShortcutTarget "${expected}" "$INSTDIR\${MAINBINARYNAME}.exe"
      Pop $AgentLinkShortcutMatches
      ${If} $AgentLinkShortcutMatches = 1
        !insertmacro UnpinShortcut "${expected}"
        Delete "${expected}"
      ${EndIf}
    ${EndIf}
  ${EndIf}
  ; These are our own discrete receipt values, not the product registry key.
  DeleteRegValue SHCTX "${MANUPRODUCTKEY}" "${receipt}Path"
  DeleteRegValue SHCTX "${MANUPRODUCTKEY}" "${receipt}High"
  DeleteRegValue SHCTX "${MANUPRODUCTKEY}" "${receipt}Low"
  ClearErrors
!macroend

; Expanded by NSIS_HOOK_PREFINISHPAGE after Tauri defines the install
; variables and imports shell.nsh. The desktop callback replaces the
; upstream finish-page callback, which runs AFTER POSTINSTALL.
!macro AgentLinkShortcutFunctions
  Function AgentLinkCanCreateShortcut
    StrCpy $AgentLinkCreateShortcut 0
    ${If} $WixUninstallKey != ""
      StrCpy $AgentLinkCreateShortcut 1
    ${ElseIf} $UpdateMode <> 1
    ${AndIf} $NoShortcutMode <> 1
      StrCpy $AgentLinkCreateShortcut 1
    ${EndIf}
  FunctionEnd

  Function AgentLinkCreateDesktopShortcut
    Call AgentLinkCanCreateShortcut
    !insertmacro AgentLinkEnsureShortcut "$DESKTOP\${PRODUCTNAME}.lnk" "$DESKTOP\AgentLink.lnk" "AgentLinkDesktopShortcut"
  FunctionEnd

  Function AgentLinkCreateStartMenuShortcuts
    ; Recognize both old root and a previously selected Start menu folder.
    ; No folder trees are removed and no arbitrary link names are scanned.
    StrCpy $AgentLinkCreateShortcut 0
    !insertmacro AgentLinkEnsureShortcut "$SMPROGRAMS\${PRODUCTNAME}.lnk" "$SMPROGRAMS\AgentLink.lnk" "AgentLinkMenuShortcut"
    ${If} $AppStartMenuFolder != ""
      !insertmacro AgentLinkEnsureShortcut "$SMPROGRAMS\$AppStartMenuFolder\${PRODUCTNAME}.lnk" "$SMPROGRAMS\$AppStartMenuFolder\AgentLink.lnk" "AgentLinkFolderShortcut"
    ${EndIf}
    Call AgentLinkCanCreateShortcut
    !if "${STARTMENUFOLDER}" != ""
      ${If} $AgentLinkCreateShortcut = 1
        CreateDirectory "$SMPROGRAMS\$AppStartMenuFolder"
      ${EndIf}
      !insertmacro AgentLinkEnsureShortcut "$SMPROGRAMS\$AppStartMenuFolder\${PRODUCTNAME}.lnk" "$SMPROGRAMS\$AppStartMenuFolder\AgentLink.lnk" "AgentLinkFolderShortcut"
    !else
      !insertmacro AgentLinkEnsureShortcut "$SMPROGRAMS\${PRODUCTNAME}.lnk" "$SMPROGRAMS\AgentLink.lnk" "AgentLinkMenuShortcut"
    !endif
  FunctionEnd

  ; Compile this function while Tauri's original IsShortcutTarget macro
  ; is still defined. The scoped legacy cleanup shim calls it later.
  Function un.AgentLinkDefaultLegacyTarget
    Pop $AgentLinkLegacyPath
    !insertmacro AgentLinkIsDefaultLegacyShortcut "$AgentLinkLegacyPath"
    Push $AgentLinkShortcutMatches
  FunctionEnd

  Function un.AgentLinkReadShortcutReceipts
    !insertmacro MUI_STARTMENU_GETFOLDER Application $AppStartMenuFolder
    StrCpy $AgentLinkOriginalMenuFolder $AppStartMenuFolder
    !insertmacro AgentLinkReadReceipt "AgentLinkDesktopShortcut" $AgentLinkDesktopPath $AgentLinkDesktopHigh $AgentLinkDesktopLow
    !insertmacro AgentLinkReadReceipt "AgentLinkMenuShortcut" $AgentLinkMenuPath $AgentLinkMenuHigh $AgentLinkMenuLow
    !insertmacro AgentLinkReadReceipt "AgentLinkFolderShortcut" $AgentLinkFolderPath $AgentLinkFolderHigh $AgentLinkFolderLow
  FunctionEnd

  Function un.AgentLinkRemoveShortcutReceipts
    !insertmacro AgentLinkDeleteOwnedShortcut "$DESKTOP\AgentLink.lnk" $AgentLinkDesktopPath $AgentLinkDesktopHigh $AgentLinkDesktopLow "AgentLinkDesktopShortcut"
    !insertmacro AgentLinkDeleteOwnedShortcut "$SMPROGRAMS\AgentLink.lnk" $AgentLinkMenuPath $AgentLinkMenuHigh $AgentLinkMenuLow "AgentLinkMenuShortcut"
    ${If} $AgentLinkOriginalMenuFolder != ""
      !insertmacro AgentLinkDeleteOwnedShortcut "$SMPROGRAMS\$AgentLinkOriginalMenuFolder\AgentLink.lnk" $AgentLinkFolderPath $AgentLinkFolderHigh $AgentLinkFolderLow "AgentLinkFolderShortcut"
    ${EndIf}
  FunctionEnd
!macroend
