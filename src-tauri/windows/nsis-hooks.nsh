; NSIS lifecycle hooks for Waylode.
; - Pre-install: stops running helper daemons, migrates HKCU\...\Run\GitPulse ->
;   Run\Waylode, removes prior GitPulse NSIS installs (honoring UninstallString
;   even when manufacturer keys are absent), and cleanly removes legacy GitPulse
;   or Waylode MSI installations in HKCU/HKLM via msiexec /x.
; - Pre-uninstall: stops running helper daemons before files are removed.
; - Post-uninstall: removes HKCU Run\Waylode and StartupApproved\Run\Waylode.
; User profile data (%APPDATA%\GitPulse, %APPDATA%\Waylode) and WebView2 data
; (%LOCALAPPDATA%\dev.vbcr.gitpulse) are preserved across migrations and default
; uninstalls.

!macro WAYLODE_STOP_HELPERS
  Push $R0
  nsExec::Exec '"$SYSDIR\taskkill.exe" /F /IM wayloded.exe'
  Pop $R0
  nsExec::Exec '"$SYSDIR\taskkill.exe" /F /IM waylode-mcp.exe'
  Pop $R0
  nsExec::Exec '"$SYSDIR\taskkill.exe" /F /IM waylode-ptyd.exe'
  Pop $R0
  Pop $R0
!macroend

!macro WAYLODE_UNINSTALL_MSI ROOT
  Push $R0
  Push $R1
  Push $R2
  Push $R3
  Push $R4
  Push $R5
  Push $R6

  StrCpy $R0 0
  ${Do}
    EnumRegKey $R1 ${ROOT} "Software\Microsoft\Windows\CurrentVersion\Uninstall" $R0
    ${If} $R1 == ""
      ${ExitDo}
    ${EndIf}

    ReadRegDWORD $R2 ${ROOT} "Software\Microsoft\Windows\CurrentVersion\Uninstall\$R1" "WindowsInstaller"
    ${If} $R2 == 1
      ReadRegStr $R3 ${ROOT} "Software\Microsoft\Windows\CurrentVersion\Uninstall\$R1" "DisplayName"
      ${If} $R3 == "Waylode"
      ${OrIf} $R3 == "GitPulse"
        StrCpy $R4 "1"
        ClearErrors
!if "${ROOT}" == "HKLM"
        ; Handle UAC elevation gracefully when removing a per-machine HKLM MSI.
        UserInfo::GetAccountType
        Pop $R5
        ${If} $R5 == "Admin"
          ExecWait '"$SYSDIR\msiexec.exe" /x $R1 /qn /norestart' $R4
        ${Else}
          ExecShellWait "runas" "$SYSDIR\msiexec.exe" '/x $R1 /qn /norestart'
          ${IfNot} ${Errors}
            StrCpy $R4 "0"
          ${EndIf}
        ${EndIf}
!else
        ExecWait '"$SYSDIR\msiexec.exe" /x $R1 /qn /norestart' $R4
!endif
        ; Only treat removal as complete when msiexec succeeded (0, 3010, or 1641)
        ; and removed its own Uninstall registry key; never delete registry keys
        ; manually if msiexec fails or UAC elevation is cancelled.
        ${IfNot} ${Errors}
          ${If} $R4 == "0"
          ${OrIf} $R4 == "3010"
          ${OrIf} $R4 == "1641"
            ReadRegStr $R6 ${ROOT} "Software\Microsoft\Windows\CurrentVersion\Uninstall\$R1" "DisplayName"
            ${If} $R6 == ""
              ; Subkey was removed by msiexec, so subsequent keys shifted down by 1.
              ${Continue}
            ${EndIf}
          ${EndIf}
        ${EndIf}
      ${EndIf}
    ${EndIf}

    IntOp $R0 $R0 + 1
  ${Loop}

  Pop $R6
  Pop $R5
  Pop $R4
  Pop $R3
  Pop $R2
  Pop $R1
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

  ; Stop running helper daemons so binaries are not locked during upgrade or migration.
  !insertmacro WAYLODE_STOP_HELPERS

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

      ; Only wipe Uninstall\GitPulse when no legacy uninstaller failed in place,
      ; so a broken uninstall never leaves orphaned binaries without an entry.
      ${IfNot} ${Errors}
      ${AndIf} $R2 == "0"
      ${AndIfNot} ${FileExists} "$R1\uninstall.exe"
        DeleteRegKey HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\GitPulse"
        DeleteRegKey HKCU "Software\vbcr\GitPulse"
        DeleteRegKey /ifempty HKCU "Software\vbcr"
        DeleteRegKey HKCU "Software\gitpulse\GitPulse"
        DeleteRegKey /ifempty HKCU "Software\gitpulse"
      ${EndIf}
    ${Else}
      ; Manufacturer keys are absent: honor $R0 UninstallString directly.
      StrCpy $R8 $R0
      StrCpy $R9 $R8 1
      ${If} $R9 == '"'
        StrCpy $R8 $R8 "" 1
        StrCpy $R9 $R8 1 -1
        ${If} $R9 == '"'
          StrCpy $R8 $R8 -1
        ${EndIf}
      ${EndIf}

      ${If} ${FileExists} "$R8"
        StrCpy $R2 "1"
        ClearErrors
        ExecWait '"$R8" /S' $R2
      ${Else}
        ClearErrors
        StrCpy $R2 "0"
      ${EndIf}

      ${IfNot} ${Errors}
      ${AndIf} $R2 == "0"
        DeleteRegKey HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\GitPulse"
      ${EndIf}
    ${EndIf}
  ${EndIf}

  ; Detect and remove legacy GitPulse and Waylode MSI installations in HKCU and HKLM
  ; so migrating from MSI to NSIS leaves a single Add/Remove Programs entry.
  !insertmacro WAYLODE_UNINSTALL_MSI HKCU
  !insertmacro WAYLODE_UNINSTALL_MSI HKLM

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

!macro NSIS_HOOK_PREUNINSTALL
  ; Stop helper daemons before deleting installed files.
  !insertmacro WAYLODE_STOP_HELPERS
!macroend

!macro NSIS_HOOK_POSTUNINSTALL
  ; Clean up Waylode autostart registry entries while preserving %APPDATA%\Waylode.
  DeleteRegValue HKCU "Software\Microsoft\Windows\CurrentVersion\Run" "Waylode"
  DeleteRegValue HKCU "Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run" "Waylode"
!macroend
