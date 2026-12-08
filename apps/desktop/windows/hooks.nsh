; Lets phones on the DM's home wifi reach the wifi table (TCP 4611), on Private networks only,
; so Windows needn't ask the first time it's turned on. Adding a firewall rule needs an
; installer run as administrator; a per-user install skips it quietly and Windows asks instead
; (the app's notice says what to choose).

!macro NSIS_HOOK_POSTINSTALL
  nsExec::Exec 'netsh advfirewall firewall delete rule name="Yuki VTT Server wifi table"'
  nsExec::Exec 'netsh advfirewall firewall add rule name="Yuki VTT Server wifi table" dir=in action=allow protocol=TCP localport=4611 profile=private program="$INSTDIR\yuki-vtt-server-desktop.exe"'
!macroend

!macro NSIS_HOOK_PREUNINSTALL
  nsExec::Exec 'netsh advfirewall firewall delete rule name="Yuki VTT Server wifi table"'
!macroend
