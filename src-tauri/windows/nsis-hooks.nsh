; NSIS installer hooks for Waylode.
;
; Helpers in use. Windows refuses to overwrite a program that is running, and an
; agent can hold waylode-mcp.exe (or the daemon hold wayloded.exe) through an
; upgrade. Nothing is closed here: a helper that is running is moved aside,
; which Windows allows, and a copy is put back under its own name at once. The
; copy is not in use, so Tauri's installer can replace or delete it. Both PRE
; hooks run before Tauri asks to close the app, where a person can still cancel,
; so every step here has to leave a working helper behind.
;
; The pre-install hook also cleans up a prior GitPulse NSIS (-setup.exe) installation before installing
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

  ; Before anything else: neither a refused question nor a failed legacy
  ; uninstall may leave a helper locked. The macro is defined below.
  !insertmacro WAYLODE_FOR_EACH_HELPER WAYLODE_MOVE_ASIDE_FOR_INSTALL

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
    ${ElseIf} $PassiveMode <> 1
      ; Neither manufacturer key says where GitPulse is, so only its uninstall
      ; entry does. Take that as a path (quotes stripped, nothing after it), and
      ; ask before running it. A silent install answers No, and an update, which
      ; runs in passive mode, is not stopped by a question.
      StrCpy $R8 $R0
      StrCpy $R9 $R8 1
      ${If} $R9 == '"'
        StrCpy $R8 $R8 "" 1
        StrCpy $R9 $R8 1 -1
        ${If} $R9 == '"'
          StrCpy $R8 $R8 -1
        ${EndIf}
      ${EndIf}
      ${GetFileName} "$R8" $R7
      ${GetParent} "$R8" $R9
      ${If} $R7 == "uninstall.exe"
      ${AndIf} $R9 != ""
      ${AndIf} ${FileExists} "$R8"
      ${AndIf} ${Cmd} `MessageBox MB_YESNO|MB_ICONQUESTION "An older GitPulse is still installed at $R9. Remove it now? Your settings and data are kept." /SD IDNO IDYES`
        StrCpy $R2 "1"
        ClearErrors
        ExecWait '"$R8" /S _?=$R9' $R2
        ${IfNot} ${Errors}
        ${AndIf} $R2 == "0"
          Delete "$R8"
          RMDir "$R9"
          ${IfNot} ${FileExists} "$R8"
            DeleteRegKey HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\GitPulse"
          ${EndIf}
        ${EndIf}
      ${EndIf}
      ClearErrors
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

; The programs beside waylode.exe. Tauri's installer handles waylode.exe itself,
; and the terminal host (waylode-ptyd) does not run on Windows.
!macro WAYLODE_FOR_EACH_HELPER ACTION
  !insertmacro ${ACTION} "wayloded.exe"
  !insertmacro ${ACTION} "waylode-mcp.exe"
  !insertmacro ${ACTION} "waylode-hook.exe"
  !insertmacro ${ACTION} "wl.exe"
  !insertmacro ${ACTION} "waylode-rustc.exe"
!macroend

; Frees the name of one helper that is running, by moving it into FOLDER and
; copying it back. A helper that is not running is left alone, and so is one
; Windows refuses to move: the installer then meets the locked file as before.
!macro WAYLODE_MOVE_ASIDE NAME FOLDER
  Push $R0
  Push $R1
  ${If} ${FileExists} "$INSTDIR\${NAME}"
    ; Opening for writing is refused exactly when overwriting would be.
    ClearErrors
    FileOpen $R0 "$INSTDIR\${NAME}" a
    ${If} ${Errors}
      StrCpy $R1 "${FOLDER}\${NAME}.waylode-old"
      Delete "$R1"
      ${If} ${FileExists} "$R1"
        ; An earlier upgrade's copy is itself still running.
        System::Call 'kernel32::GetTickCount() i .R0'
        StrCpy $R1 "$R1-$R0"
      ${EndIf}
      ClearErrors
      Rename "$INSTDIR\${NAME}" "$R1"
      ${If} ${FileExists} "$INSTDIR\${NAME}"
        ; Refused. With FOLDER on another drive Windows copies the file, cannot
        ; remove the running one and still reports success; drop that copy.
        Delete "$R1"
        DetailPrint "${NAME} is still in use."
      ${Else}
        ClearErrors
        CopyFiles /SILENT "$R1" "$INSTDIR\${NAME}"
        ${If} ${Errors}
        ${OrIfNot} ${FileExists} "$INSTDIR\${NAME}"
          ; Clear whatever part was copied, then put the original back.
          Delete "$INSTDIR\${NAME}"
          Rename "$R1" "$INSTDIR\${NAME}"
        ${EndIf}
      ${EndIf}
    ${Else}
      FileClose $R0
    ${EndIf}
    ClearErrors
  ${EndIf}
  Pop $R1
  Pop $R0
!macroend

!macro WAYLODE_MOVE_ASIDE_FOR_INSTALL NAME
  !insertmacro WAYLODE_MOVE_ASIDE "${NAME}" "$INSTDIR"
!macroend

; Out of the install folder, so that the folder can be removed.
!macro WAYLODE_MOVE_ASIDE_FOR_UNINSTALL NAME
  !insertmacro WAYLODE_MOVE_ASIDE "${NAME}" "$TEMP"
!macroend

; A helper the installer failed to write comes back from its old file. The old
; files are then deleted; one still running stays until the next install.
!macro WAYLODE_SETTLE_HELPER NAME
  ${IfNot} ${FileExists} "$INSTDIR\${NAME}"
  ${AndIf} ${FileExists} "$INSTDIR\${NAME}.waylode-old"
    Rename "$INSTDIR\${NAME}.waylode-old" "$INSTDIR\${NAME}"
  ${EndIf}
  Delete "$INSTDIR\${NAME}.waylode-old*"
!macroend

!macro WAYLODE_DELETE_OLD_HELPER NAME
  Delete "$INSTDIR\${NAME}.waylode-old*"
  Delete "$TEMP\${NAME}.waylode-old*"
!macroend

!macro NSIS_HOOK_POSTINSTALL
  !insertmacro WAYLODE_FOR_EACH_HELPER WAYLODE_SETTLE_HELPER
  ClearErrors
!macroend

; Deletes nothing: a person can still cancel, and Tauri's uninstaller removes the
; copies itself once the app is closed.
!macro NSIS_HOOK_PREUNINSTALL
  !insertmacro WAYLODE_FOR_EACH_HELPER WAYLODE_MOVE_ASIDE_FOR_UNINSTALL
!macroend

!macro NSIS_HOOK_POSTUNINSTALL
  !insertmacro WAYLODE_FOR_EACH_HELPER WAYLODE_DELETE_OLD_HELPER
  ; Tauri tried this before the old files were gone. It removes only an empty folder.
  RMDir "$INSTDIR"
  ClearErrors
!macroend
