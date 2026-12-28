; The app can add "Copy with Slipstream" to Explorer. Take it away with the app, or it would point at nothing.
!macro NSIS_HOOK_POSTUNINSTALL
  ${If} $UpdateMode <> 1
    DeleteRegKey HKCU "Software\Classes\*\shell\Slipstream"
    DeleteRegKey HKCU "Software\Classes\Directory\shell\Slipstream"
  ${EndIf}
!macroend
