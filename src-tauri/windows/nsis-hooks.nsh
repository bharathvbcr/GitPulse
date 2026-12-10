; NSIS install and uninstall hooks for Waylode.
; - Pre-install stops running Waylode helper daemons, migrates legacy GitPulse
;   autostart state, cleans up a prior GitPulse NSIS (-setup.exe) installation
;   (via manufacturer keys or UninstallString fallback), and detects machine-wide
;   HKLM GitPulse NSIS/MSI installations so they are surfaced safely.
; - Pre-uninstall and post-uninstall stop running helper daemons and delete
;   HKCU Run and StartupApproved\Run autostart values for Waylode and any
;   leftover GitPulse registrations.
; Covers both pre-rename bundle identifiers:
;   - dev.vbcr.gitpulse     (MANUFACTURER=vbcr     -> HKCU\Software\vbcr\GitPulse)
;   - com.gitpulse.desktop  (MANUFACTURER=gitpulse -> HKCU\Software\gitpulse\GitPulse)
; User profile data (%APPDATA%\GitPulse, %APPDATA%\Waylode) and WebView2 data
; (%LOCALAPPDATA%\dev.vbcr.gitpulse) are preserved during upgrades and default uninstalls.

; Stop auxiliary Waylode helper daemons so binaries can be upgraded or removed cleanly.
!macro WAYLODE_STOP_HELPER_DAEMONS
  Push $R0
  nsExec::Exec '"$SYSDIR\taskkill.exe" /F /T /IM wayloded.exe'
  Pop $R0
  nsExec::Exec '"$SYSDIR\taskkill.exe" /F /T /IM waylode-mcp.exe'
  Pop $R0
  nsExec::Exec '"$SYSDIR\taskkill.exe" /F /T /IM waylode-ptyd.exe'
  Pop $R0
  ClearErrors
  Pop $R0
!macroend

!macro NSIS_HOOK_PREINSTALL
  Push $R0
  Push $R1
  Push $R2
  Push $R3
  Push $R4
  Push $R5
  Push $R6
  Push $R7
  Push $R8
  Push $R9

  ; Stop running helper daemons before upgrading binaries.
  !insertmacro WAYLODE_STOP_HELPER_DAEMONS

  ; Migrate Windows autostart BEFORE running the legacy uninstaller (which deletes Run\GitPulse).
  ; Respect Windows 10/11 StartupApproved\Run disabled state (odd first byte of REG_BINARY)
  ; so users who explicitly disabled GitPulse in Task Manager do not get Waylode re-enabled.
  ReadRegStr $R3 HKCU "Software\Microsoft\Windows\CurrentVersion\Run" "GitPulse"
  ${If} $R3 != ""
    StrCpy $R5 "0"
    System::Call '*(i 16)p.R6'
    System::Alloc 16
    Pop $R7
    ${If} $R6 != 0
    ${AndIf} $R7 != 0
      ; HKEY_CURRENT_USER = 0x80000001, RRF_RT_REG_BINARY = 0x00000008
      System::Call 'advapi32::RegGetValueW(p 0x80000001, w "Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run", w "GitPulse", i 0x00000008, *i .R8, p $R7, p $R6) i.R9'
      ${If} $R9 == 0
        System::Call '*$R7(&i1 .R8)'
        IntOp $R5 $R8 & 1
      ${EndIf}
    ${EndIf}
    ${If} $R7 != 0
      System::Free $R7
    ${EndIf}
    ${If} $R6 != 0
      System::Free $R6
    ${EndIf}

    ${If} $R5 == 0
      ReadRegStr $R4 HKCU "Software\Microsoft\Windows\CurrentVersion\Run" "Waylode"
      ${If} $R4 == ""
        WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Run" "Waylode" '"$INSTDIR\waylode.exe" --background'
      ${EndIf}
    ${EndIf}
    DeleteRegValue HKCU "Software\Microsoft\Windows\CurrentVersion\Run" "GitPulse"
    DeleteRegValue HKCU "Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run" "GitPulse"
  ${EndIf}

  ; Check current-user uninstall entry written by GitPulse's NSIS installer.
  ReadRegStr $R0 HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\GitPulse" "UninstallString"
  ${If} $R0 != ""
    ; Check both manufacturer keys (dev.vbcr.gitpulse -> vbcr, com.gitpulse.desktop -> gitpulse).
    ReadRegStr $R1 HKCU "Software\vbcr\GitPulse" ""
    ${If} $R1 == ""
      ReadRegStr $R1 HKCU "Software\gitpulse\GitPulse" ""
    ${EndIf}

    ; Fall back to deriving the legacy install directory from $R0 (UninstallString)
    ; when both manufacturer registry keys are absent.
    ${If} $R1 == ""
      StrCpy $R3 $R0
      StrCpy $R4 $R3 1
      ${If} $R4 == '"'
        StrCpy $R3 $R3 "" 1
      ${EndIf}
      StrCpy $R4 $R3 1 -1
      ${If} $R4 == '"'
        StrCpy $R3 $R3 -1
      ${EndIf}
      StrCpy $R4 $R3 "" -14
      ${If} $R4 == "\uninstall.exe"
        StrCpy $R1 $R3 -14
      ${EndIf}
    ${EndIf}

    ${If} $R1 != ""
      ${If} ${FileExists} "$R1\uninstall.exe"
        ; Run the legacy uninstaller silently in-place (_?= keeps ExecWait synchronous;
        ; DeleteAppDataCheckboxState defaults to 0 so user data is preserved).
        ; Initialize $R2 to non-zero and ClearErrors so a spawn failure (which leaves $R2
        ; untouched and sets the error flag) never masquerades as exit code 0.
        StrCpy $R2 "1"
        ClearErrors
        ExecWait '"$R1\uninstall.exe" /S _?=$R1' $R2
        ${IfNot} ${Errors}
        ${AndIf} $R2 == "0"
          Delete "$R1\uninstall.exe"
          RMDir "$R1"
        ${EndIf}
      ${Else}
        ClearErrors
        StrCpy $R2 "0"
      ${EndIf}

      ; Only wipe Uninstall\GitPulse when no legacy uninstaller failed in place
      ; and no legacy binary remains, so a broken uninstall never leaves orphaned binaries.
      ${IfNot} ${Errors}
      ${AndIf} $R2 == "0"
      ${AndIfNot} ${FileExists} "$R1\uninstall.exe"
      ${AndIfNot} ${FileExists} "$R1\gitpulse.exe"
        DeleteRegKey HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\GitPulse"
        DeleteRegKey HKCU "Software\vbcr\GitPulse"
        DeleteRegKey /ifempty HKCU "Software\vbcr"
        DeleteRegKey HKCU "Software\gitpulse\GitPulse"
        DeleteRegKey /ifempty HKCU "Software\gitpulse"
      ${EndIf}
    ${ElseIf} $R3 != ""
    ${AndIf} ${FileExists} "$R3"
      ; Non-standard UninstallString executable path: run silently and only clear
      ; Uninstall\GitPulse if it exits cleanly with status 0 and removes itself.
      StrCpy $R2 "1"
      ClearErrors
      ExecWait '"$R3" /S' $R2
      ${IfNot} ${Errors}
      ${AndIf} $R2 == "0"
      ${AndIfNot} ${FileExists} "$R3"
        DeleteRegKey HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\GitPulse"
      ${EndIf}
    ${EndIf}
  ${EndIf}

  ; Detect machine-wide legacy GitPulse installations (NSIS or MSI) in HKLM.
  ; A per-user NSIS installer cannot safely elevate to uninstall HKLM packages
  ; or remove HKLM keys, so surface detected entries without silently skipping them.
  StrCpy $R7 "0"
  ReadRegStr $R8 HKLM "Software\Microsoft\Windows\CurrentVersion\Uninstall\GitPulse" "UninstallString"
  ${If} $R8 != ""
    StrCpy $R7 "1"
    DetailPrint "Detected machine-wide GitPulse NSIS installation in HKLM."
  ${Else}
    StrCpy $R3 0
    ${Do}
      EnumRegKey $R4 HKLM "Software\Microsoft\Windows\CurrentVersion\Uninstall" $R3
      ${If} $R4 == ""
        ${ExitDo}
      ${EndIf}
      ReadRegStr $R5 HKLM "Software\Microsoft\Windows\CurrentVersion\Uninstall\$R4" "DisplayName"
      ${If} $R5 == "GitPulse"
        ReadRegStr $R6 HKLM "Software\Microsoft\Windows\CurrentVersion\Uninstall\$R4" "UninstallString"
        ${If} $R6 != ""
          StrCpy $R7 "1"
          DetailPrint "Detected machine-wide GitPulse installation in HKLM ($R4)."
          ${ExitDo}
        ${EndIf}
      ${EndIf}
      IntOp $R3 $R3 + 1
    ${Loop}
  ${EndIf}
  ${If} $R7 == "1"
    ${IfNot} ${Silent}
      MessageBox MB_OK|MB_ICONINFORMATION "A machine-wide GitPulse installation was detected. To avoid duplicate entries in Installed Apps, uninstall GitPulse from Windows Settings (or run the Waylode .msi installer to upgrade an MSI installation in place)."
    ${EndIf}
  ${EndIf}

  Pop $R9
  Pop $R8
  Pop $R7
  Pop $R6
  Pop $R5
  Pop $R4
  Pop $R3
  Pop $R2
  Pop $R1
  Pop $R0
!macroend

; Remove Waylode and any leftover legacy GitPulse login autostart values from HKCU.
!macro WAYLODE_CLEANUP_AUTOSTART
  DeleteRegValue HKCU "Software\Microsoft\Windows\CurrentVersion\Run" "Waylode"
  DeleteRegValue HKCU "Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run" "Waylode"
  DeleteRegValue HKCU "Software\Microsoft\Windows\CurrentVersion\Run" "GitPulse"
  DeleteRegValue HKCU "Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run" "GitPulse"
  ClearErrors
!macroend

!macro NSIS_HOOK_PREUNINSTALL
  ; Stop running helper daemons before file removal and clear HKCU autostart keys.
  ; User profile data (%APPDATA%\Waylode and %APPDATA%\GitPulse) is preserved.
  !insertmacro WAYLODE_STOP_HELPER_DAEMONS
  !insertmacro WAYLODE_CLEANUP_AUTOSTART
!macroend

!macro NSIS_HOOK_POSTUNINSTALL
  ; Ensure no Waylode or legacy GitPulse autostart entries remain after uninstall.
  !insertmacro WAYLODE_CLEANUP_AUTOSTART
!macroend
