# SPDX-License-Identifier: MIT
# Opt-in only. Run from a fresh Windows user with no existing product registration.
[CmdletBinding()]
param(
  [Parameter(Mandatory)][string] $Installer,
  [Parameter(Mandatory)][string] $NewTestDirectory,
  [Parameter(Mandatory)][switch] $AllowTemporaryShortcuts
)
$ErrorActionPreference='Stop'
if (!$AllowTemporaryShortcuts -or !$IsWindows) {throw 'Requires explicit opt-in and Windows PowerShell 7.'}
$setup=(Resolve-Path -LiteralPath $Installer).ProviderPath
$version=(Get-Content -LiteralPath "$PSScriptRoot\..\package.json" -Raw | ConvertFrom-Json).version
$base=(New-Item -ItemType Directory -Path $NewTestDirectory).FullName
$oldHome=$env:OPENCOT_AGENT_HOME
$prefix=Join-Path $base '安装 测试'
$app=Join-Path $prefix 'app'
$launcher=Join-Path $app 'OpenCoT Agent.exe'
$arp='HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\OpenCoTAgent'
$desktop=Join-Path ([Environment]::GetFolderPath('DesktopDirectory')) 'OpenCoT Agent.lnk'
$menu=Join-Path ([Environment]::GetFolderPath('Programs')) 'OpenCoT Agent.lnk'
$run='HKCU:\Software\Microsoft\Windows\CurrentVersion\Run'
function Assert-EmptyShell {
 foreach ($path in @($arp,$menu,$desktop)) { if (Test-Path -LiteralPath $path) {throw "existing $path"} }
 if ((Get-Item -LiteralPath $run).GetValue('OpenCoTAgent')) {throw 'startup exists'}
}
function Test-Install {
 if ((Get-ItemProperty -LiteralPath $arp).InstallLocation -ne $prefix -or (Get-ItemProperty -LiteralPath $arp).DisplayVersion -ne $version) {throw 'bad ARP'}
 $shell=New-Object -ComObject WScript.Shell
 foreach ($lnk in @($desktop,$menu)) {
   $item=$shell.CreateShortcut($lnk)
   if (!(Test-Path -LiteralPath $lnk) -or $item.TargetPath -ne $launcher -or $item.Arguments) {throw "shortcut mismatch: $lnk"}
 }
 if ((Get-Item -LiteralPath $run).GetValue('OpenCoTAgent')) {throw 'unexpected autostart'}
 'Desktop, start menu, ARP and startup verified.'
}
function Invoke-Setup {
 $p=Start-Process -WindowStyle Hidden -Wait -PassThru -FilePath $setup -ArgumentList "/S /D=$prefix"
 if ($p.ExitCode -ne 0) {throw "installation failed $($p.ExitCode)"}
 Test-Install
}
function Invoke-AppCli {
 $result=& "$app\node.exe" "$app\src\cli.mjs" @args --json
 if($LASTEXITCODE){throw "CLI failed $args"}
 return ($result|ConvertFrom-Json)
}
function Test-BusyInstall {
 $previousHome = $env:OPENCOT_AGENT_HOME
 $otherHome = Join-Path $base '第二个实例'
 $other = $null
 try {
  $env:OPENCOT_AGENT_HOME = $otherHome
  $other = Start-Process -FilePath $launcher -ArgumentList '--startup' -WindowStyle Hidden -PassThru
  if ($other.WaitForExit(1800)) {throw 'second profile tray did not start'}
  $env:OPENCOT_AGENT_HOME = $previousHome
  $before = (Get-Item -LiteralPath $launcher).CreationTimeUtc
  $attempt = Start-Process -FilePath $setup -WindowStyle Hidden -PassThru -Wait -ArgumentList "/S /D=$prefix"
  if (!$attempt.ExitCode -or (Get-Item -LiteralPath $launcher).CreationTimeUtc -ne $before) {throw 'update replaced a busy installation'}
  Test-Install
  if (Test-Path -LiteralPath "$prefix\incoming") {throw 'staging files left behind'}
  Start-Process -FilePath "$prefix\Uninstall.exe" -ArgumentList '/S' -WindowStyle Hidden -Wait
  Test-Install
  if ($other.HasExited -or !(Test-Path -LiteralPath "$app\src\cli.mjs") -or !(Test-Path -LiteralPath "$prefix\Uninstall.exe")) {
   throw 'uninstall touched another profile'
  }
  'Second tray blocks upgrade and uninstall without losing files or shortcuts.'
 } finally {
  try {
   $env:OPENCOT_AGENT_HOME = $otherHome
   if ($other -and !$other.HasExited) {
    Start-Process -FilePath $launcher -ArgumentList '--quit' -WindowStyle Hidden -Wait
    if (!$other.WaitForExit(8000)) {throw 'second profile tray stayed alive'}
   }
  } finally { $env:OPENCOT_AGENT_HOME = $previousHome }
 }
}
function Invoke-Remove {
 if ((Get-ItemProperty -LiteralPath $arp).InstallLocation -ne $prefix) {throw 'wrong install path'}
 foreach ($path in @($base,$prefix,$app,"$prefix\Uninstall.exe")) {
  $item=Get-Item -LiteralPath $path -Force
  if((Resolve-Path -LiteralPath $path).ProviderPath -ne $path -or $item.FullName -ne $path -or $item.LinkType -or ($item.Attributes -band [IO.FileAttributes]::ReparsePoint)) {throw 'unexpected target'}
 }
 $p=Start-Process -WindowStyle Hidden -Wait -PassThru -FilePath "$prefix\Uninstall.exe" -ArgumentList '/S'
 if ($p.ExitCode) {throw "uninstall failed $($p.ExitCode)"}
 Assert-EmptyShell
 'Shell clean after uninstall.'
}

try {
 Assert-EmptyShell
 $env:OPENCOT_AGENT_HOME=Join-Path $base '我的 数据'
 $sentinel=New-Item -Path "$base\keep.txt" -ItemType File -Value 'unchanged'
 $attempt=Start-Process -FilePath $setup -WindowStyle Hidden -PassThru -Wait -ArgumentList "/S /D=$base"
 if (!$attempt.ExitCode -or (Get-Content -LiteralPath $sentinel.FullName -Raw) -ne 'unchanged') {throw 'directory guard failed'}
 Assert-EmptyShell
 Invoke-Setup
 if ((& "$app\opencot-agent.cmd" --version) -ne $version) {throw 'unexpected bundled CLI version'}
 if ((& "$app\node.exe" "$app\windows\shell.mjs" inspect | ConvertFrom-Json).configured) {throw 'unexpected profile'}
 Test-BusyInstall
 Invoke-AppCli init --model local-test | Out-Null
 $tray=Start-Process -FilePath $launcher -ArgumentList '--startup' -WindowStyle Hidden -PassThru
 for ($i=0;$i -lt 20;++$i) {
  Start-Sleep -Milliseconds 400
  $live=Invoke-AppCli status
  if ($live.state -eq 'ready' -or $tray.HasExited) {break}
 }
 if ($tray.HasExited -or $live.state -ne 'ready'){throw 'tray startup'}
 "worker $($live.pid), $($live.version)"
 $again=Start-Process -WindowStyle Hidden -FilePath $launcher -ArgumentList '--startup' -PassThru
 if(!$again.WaitForExit(3500) -or $again.ExitCode -ne 0) {throw 'second icon'}
 if ((Invoke-AppCli status).pid -ne $live.pid) {throw 'duplicate'}
 $quit=Start-Process -FilePath $launcher -WindowStyle Hidden -ArgumentList '--quit' -PassThru
 if(!$quit.WaitForExit(5000) -or !$tray.WaitForExit(8000) -or $tray.ExitCode -ne 0){throw 'quit'}
 if ((Invoke-AppCli status).pid -ne $live.pid) {throw 'stopped on exit'}
 'One worker retained on quit'
 (Invoke-AppCli memory add "安装升级保留测试" )|Out-Null
 Test-Install
 $hash=(Get-FileHash -LiteralPath "$env:OPENCOT_AGENT_HOME\config.json").Hash
 Invoke-Setup
 if ((Get-FileHash -LiteralPath "$env:OPENCOT_AGENT_HOME\config.json").Hash -ne $hash) {throw 'config changed'}
 if ((Invoke-AppCli status).state -ne 'stopped') {throw 'running after silent update'}
 if ((Invoke-AppCli start).state -ne 'ready') {throw 'restart'}
 if ((Invoke-AppCli memory search "安装升级").text -notmatch '保留测试') {throw 'memory'}
 'Upgrade preserved memory and configuration.'
 Invoke-Remove
 if (Test-Path -LiteralPath $prefix){throw 'files left after uninstall'}
 if ((Get-FileHash -LiteralPath "$env:OPENCOT_AGENT_HOME\config.json").Hash -ne $hash) {throw 'uninstall lost profile'}
 'Uninstall kept profile'
} finally {
 try {
  if ((Test-Path -LiteralPath $arp) -and (Get-ItemProperty -LiteralPath $arp).InstallLocation -eq $prefix) {Invoke-Remove}
 } finally {
  $env:OPENCOT_AGENT_HOME=$oldHome
  Write-Output "Test data retained for inspection in $base"
 }
}
