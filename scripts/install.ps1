# Installs the release build for the current user and registers it with Windows as a video player.
# Windows does not let an app make itself the default: this lists Mvp under Settings > Apps > Default apps
# and opens that page, where "Set default" finishes the job. -Update only refreshes the files and shortcuts.
param([string]$Source = (Join-Path $PSScriptRoot '..\target\release'), [switch]$Update)
$ErrorActionPreference = 'Stop'

$dest = Join-Path $env:LOCALAPPDATA 'Programs\mvp'
if (-not (Test-Path $dest)) { New-Item -ItemType Directory -Path $dest | Out-Null }
foreach ($file in 'mpv-player.exe', 'libmpv-2.dll') { Copy-Item -Path (Join-Path $Source $file) -Destination $dest -Force }
$exe = Join-Path $dest 'mpv-player.exe'
$open = '"' + $exe + '" "%1"'

# keep in step with recoder::VIDEO_SUFFIXES
$extensions = '.mp4', '.mkv', '.mov', '.avi', '.webm', '.m4v', '.wmv', '.flv', '.mpg', '.mpeg', '.ts', '.m2ts', '.mts', '.3gp', '.ogv', '.vob'

# Creates the key only when missing: New-Item -Force on an existing registry key would wipe what is under it.
function Write-RegValue([string]$Key, [string]$Name, [string]$Value) {
    if (-not (Test-Path $Key)) { New-Item -Path $Key -Force | Out-Null }
    New-ItemProperty -Path $Key -Name $Name -Value $Value -PropertyType String -Force | Out-Null
}

$classes = 'HKCU:\Software\Classes'
Write-RegValue "$classes\mvp.video" '(default)' 'Video file'
Write-RegValue "$classes\mvp.video\DefaultIcon" '(default)' ('"' + $exe + '",0')
Write-RegValue "$classes\mvp.video\shell\open\command" '(default)' $open
Write-RegValue "$classes\Applications\mpv-player.exe" 'FriendlyAppName' 'Mvp'
Write-RegValue "$classes\Applications\mpv-player.exe\shell\open\command" '(default)' $open

$capabilities = 'HKCU:\Software\mvp\Capabilities'
Write-RegValue $capabilities 'ApplicationName' 'Mvp'
Write-RegValue $capabilities 'ApplicationDescription' 'Minimal, lightweight video player'
foreach ($ext in $extensions) {
    Write-RegValue "$classes\$ext\OpenWithProgids" 'mvp.video' ''
    Write-RegValue "$classes\Applications\mpv-player.exe\SupportedTypes" $ext ''
    Write-RegValue "$capabilities\FileAssociations" $ext 'mvp.video'
}
Write-RegValue 'HKCU:\Software\RegisteredApplications' 'mvp' 'Software\mvp\Capabilities'

# tell Explorer the associations changed
Add-Type -Namespace Win32 -Name Shell -MemberDefinition '[DllImport("shell32.dll")] public static extern void SHChangeNotify(int e, int f, System.IntPtr a, System.IntPtr b);'
[Win32.Shell]::SHChangeNotify(0x08000000, 0, [IntPtr]::Zero, [IntPtr]::Zero)

# Start menu: the player, and its settings window (the same exe with --settings)
$programs = Join-Path $env:APPDATA 'Microsoft\Windows\Start Menu\Programs'
$shell = New-Object -ComObject WScript.Shell
foreach ($entry in @(@('Mvp', ''), @('Mvp Settings', '--settings'))) {
    $path = Join-Path $programs ($entry[0] + '.lnk')
    # Windows keeps a file name's old capitals when it is overwritten, so drop the lowercase shortcut first
    Remove-Item -LiteralPath $path -ErrorAction SilentlyContinue
    $link = $shell.CreateShortcut($path)
    $link.TargetPath = $exe
    $link.Arguments = $entry[1]
    $link.WorkingDirectory = $dest
    $link.Save()
}

Write-Host "Installed to $dest, registered $($extensions.Count) video types, added Mvp and Mvp Settings to the Start menu."
if (-not $Update) { Start-Process 'ms-settings:defaultapps?registeredAppUser=mvp' }
