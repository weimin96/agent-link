; Retire only the two byte-identical sidecars from previous AgentLink
; installers. Never follow links, delete a user-created collision, scan a
; directory, consult PATH, or touch the user's profile. This runs before
; Tauri replaces the two canonical executables, while comparison is possible.
Var AgentLinkSidecarName
Var AgentLinkCanonicalName
Var AgentLinkInstallRootHandle
Var AgentLinkOldHandle
Var AgentLinkCurrentHandle
Var AgentLinkOldBuffer
Var AgentLinkCurrentBuffer
Var AgentLinkSidecarInfo

!macro AgentLinkCanonicalSidecarFunctions
  Function AgentLinkRemoveOwnedSidecar
    StrCpy $AgentLinkOldHandle -1
    StrCpy $AgentLinkCurrentHandle -1
    StrCpy $AgentLinkOldBuffer 0
    StrCpy $AgentLinkCurrentBuffer 0
    StrCpy $AgentLinkSidecarInfo 0
    ; Open links themselves, and hold both regular files against writes and
    ; rename. DELETE access is requested on the old file only.
    System::Call 'kernel32::CreateFileW(w "$INSTDIR\$AgentLinkSidecarName", i 0x80010000, i 1, p 0, i 3, i 0x00200000, p 0)p.r0'
    StrCpy $AgentLinkOldHandle $0
    StrCmp $0 -1 done
    System::Call 'kernel32::CreateFileW(w "$INSTDIR\$AgentLinkCanonicalName", i 0x80000000, i 1, p 0, i 3, i 0x00200000, p 0)p.r0'
    StrCpy $AgentLinkCurrentHandle $0
    StrCmp $0 -1 done

    ; Each handle must resolve to the exact installer-managed name, even
    ; when an ancestor of the registered directory was replaced by a link.
    System::Call 'kernel32::GetFinalPathNameByHandleW(p $AgentLinkOldHandle, w .r1, i ${NSIS_MAX_STRLEN}, i 0)i.r0'
    ${If} $0 = 0
    ${OrIf} $0 >= ${NSIS_MAX_STRLEN}
      Goto done
    ${EndIf}
    StrCmp $1 "\\?\$INSTDIR\$AgentLinkSidecarName" 0 done
    System::Call 'kernel32::GetFinalPathNameByHandleW(p $AgentLinkCurrentHandle, w .r1, i ${NSIS_MAX_STRLEN}, i 0)i.r0'
    ${If} $0 = 0
    ${OrIf} $0 >= ${NSIS_MAX_STRLEN}
      Goto done
    ${EndIf}
    StrCmp $1 "\\?\$INSTDIR\$AgentLinkCanonicalName" 0 done

    ; BY_HANDLE_FILE_INFORMATION: DWORD attributes, 3 FILETIMEs, volume,
    ; sizes, link count, file index. Reject directories/reparse points and
    ; every hard-linked file, rather than deleting a name of uncertain origin.
    System::Alloc 52
    Pop $AgentLinkSidecarInfo
    StrCmp $AgentLinkSidecarInfo 0 done
    System::Call 'kernel32::GetFileInformationByHandle(p $AgentLinkOldHandle, p $AgentLinkSidecarInfo)i.r0'
    StrCmp $0 0 done
    System::Call '*$AgentLinkSidecarInfo(i.r1,i,i,i,i,i,i,i,i,i,i.r2,i,i)'
    IntOp $1 $1 & 0x410
    StrCmp $1 0 0 done
    StrCmp $2 1 0 done
    System::Call 'kernel32::GetFileInformationByHandle(p $AgentLinkCurrentHandle, p $AgentLinkSidecarInfo)i.r0'
    StrCmp $0 0 done
    System::Call '*$AgentLinkSidecarInfo(i.r1,i,i,i,i,i,i,i,i,i,i.r2,i,i)'
    IntOp $1 $1 & 0x410
    StrCmp $1 0 0 done
    StrCmp $2 1 0 done

    ; Previous Windows packages installed the exact same unsigned bytes with
    ; two filenames. Compare in 64 KiB chunks while both handles are held.
    System::Alloc 65536
    Pop $AgentLinkOldBuffer
    StrCmp $AgentLinkOldBuffer 0 done
    System::Alloc 65536
    Pop $AgentLinkCurrentBuffer
    StrCmp $AgentLinkCurrentBuffer 0 done
  compare:
    System::Call 'kernel32::ReadFile(p $AgentLinkOldHandle, p $AgentLinkOldBuffer, i 65536, *i .r3, p 0)i.r0'
    StrCmp $0 0 done
    System::Call 'kernel32::ReadFile(p $AgentLinkCurrentHandle, p $AgentLinkCurrentBuffer, i 65536, *i .r4, p 0)i.r0'
    StrCmp $0 0 done
    StrCmp $3 $4 0 done
    StrCmp $3 0 remove
    System::Call 'ntdll::RtlCompareMemory(p $AgentLinkOldBuffer, p $AgentLinkCurrentBuffer, p $3)p.r5'
    StrCmp $5 $3 compare done
  remove:
    ; FileDispositionInfo, BOOLEAN DeleteFile. Remove the *verified handle*,
    ; never a pathname reopened after verification.
    System::Call 'kernel32::SetFileInformationByHandle(p $AgentLinkOldHandle, i 4, *i 1, i 1)i.r0'
    ${If} $0 <> 0
      DetailPrint "Removed retired sidecar: $AgentLinkSidecarName"
    ${EndIf}
  done:
    ${If} $AgentLinkSidecarInfo P<> 0
      System::Free $AgentLinkSidecarInfo
    ${EndIf}
    ${If} $AgentLinkOldBuffer P<> 0
      System::Free $AgentLinkOldBuffer
    ${EndIf}
    ${If} $AgentLinkCurrentBuffer P<> 0
      System::Free $AgentLinkCurrentBuffer
    ${EndIf}
    ${If} $AgentLinkOldHandle <> -1
      System::Call 'kernel32::CloseHandle(p $AgentLinkOldHandle)'
    ${EndIf}
    ${If} $AgentLinkCurrentHandle <> -1
      System::Call 'kernel32::CloseHandle(p $AgentLinkCurrentHandle)'
    ${EndIf}
    ; Missing, unverified, locked or custom files are never forcibly removed.
    ClearErrors
  FunctionEnd

  Function AgentLinkRemoveRetiredSidecars
    Push $0
    Push $1
    Push $2
    Push $3
    Push $4
    Push $5
    StrCpy $AgentLinkInstallRootHandle -1
    ; The old installer must have registered this exact directory and app
    ; identity. Fresh installation, a user-picked folder with no receipt,
    ; and unrelated directories are all ineligible.
    ReadRegStr $0 SHCTX "${MANUPRODUCTKEY}" ""
    StrCmp $0 "" done
    GetFullPathName $0 "$0"
    StrCmp $0 "$INSTDIR" 0 done
    ReadRegStr $0 SHCTX "${UNINSTKEY}" "MainBinaryName"
    StrCmp $0 "${MAINBINARYNAME}.exe" 0 done
    ${IfNot} ${FileExists} "$INSTDIR\${MAINBINARYNAME}.exe"
      Goto done
    ${EndIf}
    ${IfNot} ${FileExists} "$INSTDIR\uninstall.exe"
      Goto done
    ${EndIf}
    ; Hold the directory against rename/deletion. Its final path must be
    ; the registered path, not an external target reached through a junction.
    System::Call 'kernel32::CreateFileW(w "$INSTDIR", i 0x80, i 3, p 0, i 3, i 0x02200000, p 0)p.r0'
    StrCpy $AgentLinkInstallRootHandle $0
    StrCmp $0 -1 done
    System::Call 'kernel32::GetFinalPathNameByHandleW(p $AgentLinkInstallRootHandle, w .r1, i ${NSIS_MAX_STRLEN}, i 0)i.r0'
    ${If} $0 = 0
    ${OrIf} $0 >= ${NSIS_MAX_STRLEN}
      Goto done
    ${EndIf}
    StrCmp $1 "\\?\$INSTDIR" 0 done
    System::Call 'kernel32::GetFileAttributesW(w "$INSTDIR")i.r0'
    IntOp $0 $0 & 0x410
    StrCmp $0 16 0 done
    StrCpy $AgentLinkSidecarName "devbridge.exe"
    StrCpy $AgentLinkCanonicalName "agentlink.exe"
    Call AgentLinkRemoveOwnedSidecar
    StrCpy $AgentLinkSidecarName "devbridge-mcp.exe"
    StrCpy $AgentLinkCanonicalName "agentlink-mcp.exe"
    Call AgentLinkRemoveOwnedSidecar
  done:
    ${If} $AgentLinkInstallRootHandle <> -1
      System::Call 'kernel32::CloseHandle(p $AgentLinkInstallRootHandle)'
    ${EndIf}
    Pop $5
    Pop $4
    Pop $3
    Pop $2
    Pop $1
    Pop $0
    ClearErrors
  FunctionEnd
!macroend
