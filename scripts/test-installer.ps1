# Installs, upgrades and removes Slipstream for the current user, checking each step. Leaves nothing behind.
param([Parameter(Mandatory)][string]$Setup, [string]$Newer)
$ErrorActionPreference = 'Stop'
$dir = "$env:LOCALAPPDATA\Slipstream"
$un = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\Slipstream'
$menus = 'HKCU:\Software\Classes\*\shell\Slipstream', 'HKCU:\Software\Classes\Directory\shell\Slipstream'
$start = "$env:APPDATA\Microsoft\Windows\Start Menu\Programs\Slipstream.lnk"
$desk = Join-Path ([Environment]::GetFolderPath('Desktop')) 'Slipstream.lnk'
$mark = "$env:APPDATA\app.slipstream.desktop\installer-test.json"
$bad = 0
function Check($what, $ok) { if ($ok) { "  ok    $what" } else { "  FAIL  $what"; $script:bad++ } }
function Run($file) { (Start-Process $file '/S' -Wait -PassThru).ExitCode }
if ((Test-Path $un) -or (Test-Path "$dir\Slipstream.exe")) { throw 'Slipstream is already installed. Uninstall it first, so this test cannot disturb it.' }
if (Get-Process Slipstream -ErrorAction SilentlyContinue) { throw 'Close Slipstream first.' }

'Fresh install'
Check 'setup reports success' ((Run $Setup) -eq 0)
foreach ($f in 'Slipstream.exe', 'slip.exe', 'WebView2Loader.dll', 'LICENSE.txt', 'THIRD-PARTY-LICENSES.txt', 'uninstall.exe') { Check $f (Test-Path "$dir\$f") }
Check 'Start menu shortcut' (Test-Path $start)
Check 'listed in installed apps' ((Get-ItemProperty $un).DisplayName -eq 'Slipstream')
Check 'slip runs' ((& "$dir\slip.exe" --version) -match '^slip \d')
New-Item -ItemType Directory -Force (Split-Path $mark) | Out-Null; '[]' | Out-File $mark -Encoding ascii

if ($Newer) {
  'Upgrade while the app is open'
  $before = (Get-ItemProperty $un).DisplayVersion
  $p = Start-Process "$dir\Slipstream.exe" -PassThru; Start-Sleep 4
  Check 'app is open' (-not $p.HasExited)
  Check 'setup reports success' ((Run $Newer) -eq 0)
  $after = (Get-ItemProperty $un).DisplayVersion
  Check "version moved from $before to $after" ($after -ne $before)
  Check 'old app was closed' $p.HasExited
  Check 'user data kept' (Test-Path $mark)
}
'App starts'
$p = Start-Process "$dir\Slipstream.exe" -PassThru; Start-Sleep 5
Check 'stays open with a window' (-not $p.HasExited -and (Get-Process -Id $p.Id).MainWindowTitle -eq 'Slipstream')
Get-Process -Id $p.Id -ErrorAction SilentlyContinue | Stop-Process -Force; Start-Sleep 2

'Uninstall'
foreach ($m in 'HKCU\Software\Classes\*\shell\Slipstream', 'HKCU\Software\Classes\Directory\shell\Slipstream') { reg add "$m\command" /ve /d test /f | Out-Null }
Check 'uninstaller reports success' ((Run "$dir\uninstall.exe") -eq 0)
for ($i = 0; $i -lt 40 -and (Test-Path $un); $i++) { Start-Sleep -Milliseconds 500 }  # it finishes from a temporary copy
Start-Sleep 1
Check 'program folder gone' (-not (Test-Path $dir))
Check 'Start menu shortcut gone' (-not (Test-Path $start))
Check 'desktop shortcut gone' (-not (Test-Path $desk))
Check 'not listed in installed apps' (-not (Test-Path $un))
foreach ($m in $menus) { Check 'right-click entry gone' (-not (Test-Path -LiteralPath $m)) }
Check 'user data kept' (Test-Path $mark)
Remove-Item $mark
if ($bad) { "$bad checks failed"; exit 1 } else { 'All checks passed' }
