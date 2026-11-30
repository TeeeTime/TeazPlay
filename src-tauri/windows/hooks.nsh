; TeazPlay NSIS installer hooks (included by Tauri's installer template).
;
; Adds an opt-out "Allow through Windows Firewall" page before the finish page and removes
; the firewall rule and autostart entry again on uninstall.

!include nsDialogs.nsh
!include LogicLib.nsh

; Header image (tauri.conf.json: headerImage) on the right, page titles on the left.
!define MUI_HEADERIMAGE_RIGHT

!define TEAZPLAY_FW_RULE "TeazPlay AirPlay Receiver"
!define TEAZPLAY_RUN_KEY "Software\Microsoft\Windows\CurrentVersion\Run"

; Inserted by the template right before the finish page is declared.
!macro NSIS_HOOK_PREFINISHPAGE
  Var TeazFirewallCheckbox
  Var TeazFirewallState

  Page custom TeazFirewallPageCreate TeazFirewallPageLeave

  Function TeazFirewallPageCreate
    ; Updates run in passive mode: keep the user's earlier choice, don't ask again.
    ${If} $PassiveMode = 1
    ${OrIf} ${Silent}
      Abort
    ${EndIf}

    !insertmacro MUI_HEADER_TEXT "Network access" "Let Apple devices on your network find and connect to TeazPlay."

    nsDialogs::Create 1018
    Pop $0
    ${If} $0 == error
      Abort
    ${EndIf}

    ${NSD_CreateLabel} 0 0 100% 84u "TeazPlay receives screen-mirroring streams from iPhone, iPad and Mac devices on your local network. Windows Firewall blocks these incoming connections unless an exception is added.$\r$\n$\r$\nThe rule only applies to the TeazPlay program and only on Private and Domain networks (not on public Wi-Fi). Windows will ask for administrator approval. The rule is removed again when you uninstall TeazPlay."
    Pop $0

    ${NSD_CreateCheckbox} 0 96u 100% 12u "&Allow TeazPlay through Windows Firewall (recommended)"
    Pop $TeazFirewallCheckbox
    ${NSD_Check} $TeazFirewallCheckbox

    nsDialogs::Show
  FunctionEnd

  Function TeazFirewallPageLeave
    ${NSD_GetState} $TeazFirewallCheckbox $TeazFirewallState
    ${If} $TeazFirewallState == ${BST_CHECKED}
      ; Replace any stale rule (e.g. from an older install location) in one elevated call.
      ExecShellWait "runas" "$SYSDIR\cmd.exe" '/c netsh advfirewall firewall delete rule name="${TEAZPLAY_FW_RULE}" >nul & netsh advfirewall firewall add rule name="${TEAZPLAY_FW_RULE}" dir=in action=allow program="$INSTDIR\${MAINBINARYNAME}.exe" enable=yes profile=private,domain' SW_HIDE
    ${EndIf}
  FunctionEnd
!macroend

!macro NSIS_HOOK_PREUNINSTALL
  ; Skip cleanup when the uninstaller runs as part of an update.
  ${If} $UpdateMode <> 1
    DeleteRegValue HKCU "${TEAZPLAY_RUN_KEY}" "${PRODUCTNAME}"

    nsExec::ExecToStack '"$SYSDIR\netsh.exe" advfirewall firewall show rule name="${TEAZPLAY_FW_RULE}"'
    Pop $0
    Pop $1
    ${If} $0 = 0
      ExecShellWait "runas" "$SYSDIR\netsh.exe" 'advfirewall firewall delete rule name="${TEAZPLAY_FW_RULE}"' SW_HIDE
    ${EndIf}
  ${EndIf}
!macroend
