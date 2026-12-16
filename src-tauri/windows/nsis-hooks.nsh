; NSIS pre-install hook for Waylode.
; Cleans up a prior GitPulse NSIS (-setup.exe) installation before installing
; Waylode so Add/Remove Programs does not retain a duplicate "GitPulse" entry.
; Covers both pre-rename bundle identifiers:
;   - dev.vbcr.gitpulse     (MANUFACTURER=vbcr     -> HKCU\Software\vbcr\GitPulse)
;   - com.gitpulse.desktop  (MANUFACTURER=gitpulse -> HKCU\Software\gitpulse\GitPulse)
; Preserves launch-at-login by migrating HKCU\...\Run\GitPulse -> Run\Waylode
; before invoking the legacy uninstaller (which would otherwise delete it).
; User profile data (%APPDATA%\GitPulse) and WebView2 data (%LOCALAPPDATA%\dev.vbcr.gitpulse)
; are preserved for Waylode's first-run migration.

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

; BEGIN GENERATED: identity-migration-url-schemes
; Registers canonical and legacy URL schemes from contracts/identity-migration.json.
!macro NSIS_HOOK_POSTINSTALL
  WriteRegStr HKCU "Software\Classes\waylode" "" "URL:Waylode Protocol"
  WriteRegStr HKCU "Software\Classes\waylode" "URL Protocol" ""
  WriteRegStr HKCU "Software\Classes\waylode\DefaultIcon" "" '"$INSTDIR\waylode.exe",0'
  WriteRegStr HKCU "Software\Classes\waylode\shell\open\command" "" '"$INSTDIR\waylode.exe" "%1"'
  WriteRegStr HKCU "Software\Classes\gitpulse" "" "URL:Waylode Protocol"
  WriteRegStr HKCU "Software\Classes\gitpulse" "URL Protocol" ""
  WriteRegStr HKCU "Software\Classes\gitpulse\DefaultIcon" "" '"$INSTDIR\waylode.exe",0'
  WriteRegStr HKCU "Software\Classes\gitpulse\shell\open\command" "" '"$INSTDIR\waylode.exe" "%1"'
!macroend

!macro NSIS_HOOK_POSTUNINSTALL
  DeleteRegKey HKCU "Software\Classes\waylode"
  DeleteRegKey HKCU "Software\Classes\gitpulse"
!macroend
; END GENERATED: identity-migration-url-schemes
