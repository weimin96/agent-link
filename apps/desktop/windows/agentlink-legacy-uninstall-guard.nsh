; Included only at the pinned Tauri 2.13.1 PREUNINSTALL expansion.
; The rest of the upstream section has exactly three legacy .lnk cleanup
; checks. Use our default-link check for them, not merely exact target.
; Other install/receipt code was already compiled with Tauri's original
; ShellLink macro. Fail compilation if a future template uses a different
; target at this point, rather than silently changing its behavior.
!macroundef IsShortcutTarget
!macro IsShortcutTarget shortcut target
  !if "${target}" != "$INSTDIR\${MAINBINARYNAME}.exe"
    !error "Unexpected Tauri legacy shortcut cleanup target"
  !endif
  Push "${shortcut}"
  Call un.AgentLinkDefaultLegacyTarget
!macroend
