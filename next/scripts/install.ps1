# Installs the release build for the current user and registers it with Windows as a video player. It takes the place of the first
# version, and of this one under its earlier name. Windows does not let an app make itself the default: this lists MVP under
# Settings > Apps > Default apps and opens that page, where "Set default" finishes the job. -Update leaves that page closed.
# -Desktop adds a shortcut there. The setup program (see pack.ps1) runs this one with its own files as -Source.
# -PlayerOnly leaves ffmpeg out, and takes away what is there of it.
# -Uninstall, which Settings > Apps > Installed apps runs, takes everything back except the user's settings.
param([string]$Source, [switch]$Update, [switch]$Desktop, [switch]$PlayerOnly, [switch]$Uninstall)
$ErrorActionPreference = 'Stop'
# The setup program shows what went wrong: whole, in every language, and without where in here that was
if ([Console]::IsErrorRedirected) { [Console]::OutputEncoding = New-Object Text.UTF8Encoding $false }
trap { [Console]::Error.WriteLine($_.Exception.Message); exit 1 }

$name = 'MVP'
$dest = Join-Path $env:LOCALAPPDATA 'Programs\mvp'
$exe = Join-Path $dest 'mvp.exe'
$script = Join-Path $dest 'install.ps1'
$shortcut = Join-Path $env:APPDATA "Microsoft\Windows\Start Menu\Programs\$name.lnk"
# the desktop has no path while the drive it was moved to is missing: then this would lie in the program's own folder, and isn't made
$onDesktop = [IO.Path]::Combine($dest, [Environment]::GetFolderPath('Desktop'), "$name.lnk")
# what may be installed: the player with libmpv and ANGLE, and from the setup program its uninstaller, the licences and ffmpeg
$ffmpeg = '(ffmpeg\.exe|ffprobe\.exe|(avcodec|avdevice|avfilter|avformat|avutil|postproc|swresample|swscale)-\d+\.dll)'
$ours = "(mvp\.exe|libmpv-2\.dll|libEGL\.dll|libGLESv2\.dll|uninstall\.exe|licences\.txt|$ffmpeg)"

$classes = 'HKCU:\Software\Classes'
$progId = 'mvp.video'
$app = "$classes\Applications\mvp.exe"
$own = 'HKCU:\Software\mvp'
$registered = 'HKCU:\Software\RegisteredApplications'
$entry = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\mvp'

# What this replaces: the program of the first version, which lay in the same folder, and all of "Mvp Next". Settings stay.
$menu = Split-Path $shortcut
$firstExe = Join-Path $dest 'mpv-player.exe'
$oldDest = Join-Path $env:LOCALAPPDATA 'Programs\mvp-next'
$oldExe = Join-Path $oldDest 'mvp-next.exe'
$oldOnDesktop = Join-Path (Split-Path $onDesktop) 'Mvp Next.lnk'
$oldProgId = 'mvp-next.video'

# keep in step with recoder::VIDEO_SUFFIXES
$extensions = '.mp4', '.mkv', '.mov', '.avi', '.webm', '.m4v', '.wmv', '.flv', '.mpg', '.mpeg', '.ts', '.m2ts', '.mts', '.3gp', '.ogv', '.vob'

# Creates the key only when missing: New-Item -Force on an existing registry key would wipe what is under it.
function Write-RegValue([string]$Key, [string]$Name, $Value, [string]$Type = 'String') {
    if (-not (Test-Path $Key)) { New-Item -Path $Key -Force | Out-Null }
    New-ItemProperty -Path $Key -Name $Name -Value $Value -PropertyType $Type -Force | Out-Null
}

# What checks a new file for viruses may keep it from being renamed, for a moment
function Move-File([string]$From, [string]$To) {
    for ($try = 1; ; $try++) {
        try { return Move-Item -LiteralPath $From -Destination $To } catch { if ($try -eq 15) { throw } }
        Start-Sleep -Milliseconds 200
    }
}

# A running player keeps its files from being overwritten, but not from being renamed. The new ones are all complete beside the old ones
# before the first of those steps aside, and if one can't, everything goes back to where it was: there is always a whole player here.
function Install-Files([string[]]$Files) {
    $aside = "$([DateTime]::Now.Ticks).old"
    $moved = New-Object Collections.Stack
    try {
        foreach ($file in $Files) { Copy-Item -LiteralPath $file -Destination (Join-Path $dest "$(Split-Path $file -Leaf).new") -Force }
        $rename = { param($from, $to) Move-File $from $to; $moved.Push(@($from, $to)) }
        foreach ($file in $Files) {
            $to = Join-Path $dest (Split-Path $file -Leaf)
            if (Test-Path -LiteralPath $to) { & $rename $to "$to.$aside" }
            & $rename "$to.new" $to
        }
    } catch {
        $why = $_
        while ($moved.Count) { $from, $to = $moved.Pop(); try { Move-File $to $from } catch { } }
        foreach ($file in $Files) { Remove-Item -LiteralPath (Join-Path $dest "$(Split-Path $file -Leaf).new") -Force -ErrorAction SilentlyContinue }
        # Windows' own words for these are long, and in its language
        switch ($why.Exception.HResult) {
            0x80070005 { throw 'No Access' }
            0x80070020 { throw 'A File Is In Use' }
            { $_ -in 0x80070027, 0x80070070 } { throw 'Disk Full' }
        }
        throw $why
    }
}

# What was put aside, and copies that never got their name. Those of a player that is still running go next time.
function Remove-Leftovers {
    Get-ChildItem -LiteralPath $dest -File | Where-Object Name -Match "^($ours|install\.ps1)(\.\d+\.old|\.new)$" | Remove-Item -Force -ErrorAction SilentlyContinue
}

# Explorer keeps its own list of what opens what. Telling it takes a compiler, which can't work where the name of the user has letters
# that aren't in this Windows' code page. Then it finds out by itself, later
function Send-AssociationsChanged {
    try {
        Add-Type -Namespace Win32 -Name Shell -MemberDefinition '[DllImport("shell32.dll")] public static extern void SHChangeNotify(int e, int f, System.IntPtr a, System.IntPtr b);'
        [Win32.Shell]::SHChangeNotify(0x08000000, 0, [IntPtr]::Zero, [IntPtr]::Zero)
    } catch { }
}

# WScript.Shell, which is known for this, fails at such names too. This one changes a shortcut that is there: an empty file will do.
function Save-Shortcut([string]$Path) {
    if (-not (Test-Path -LiteralPath $Path)) { [IO.File]::Create($Path).Close() }
    $folder = (New-Object -ComObject Shell.Application).NameSpace((Split-Path $Path))
    $link = $folder.ParseName((Split-Path $Path -Leaf)).GetLink
    $link.Path = $exe
    $link.WorkingDirectory = $dest
    $link.Save()
}

if ($Uninstall) {
    $shell = New-Object -ComObject WScript.Shell
    # 0x35: Retry and Cancel with a warning sign, 4: Retry
    while (Get-Process -Name 'mvp' -ErrorAction SilentlyContinue | Where-Object Path -eq $exe) {
        if ($shell.Popup("Close $name First", 0, $name, 0x35) -ne 4) { exit 1 }
    }
    # a folder in use can't go, and Windows may have started this in it
    Set-Location $env:TEMP
    # one that was deleted by hand is still registered
    New-Item -ItemType Directory -Path $dest -Force | Out-Null
    Get-ChildItem -LiteralPath $dest -File | Where-Object Name -Match "^$ours(\.\d+\.old|\.new)?$" | Remove-Item -Force
    Remove-Item -LiteralPath $shortcut, $onDesktop -ErrorAction SilentlyContinue
    foreach ($ext in $extensions) { Remove-ItemProperty -Path "$classes\$ext\OpenWithProgids" -Name $progId -ErrorAction SilentlyContinue }
    Remove-ItemProperty -Path $registered -Name 'mvp' -ErrorAction SilentlyContinue
    # the entry goes last, so that what failed can be tried again
    Remove-Item -Path "$classes\$progId", "$classes\$oldProgId", $app, $own, $entry -Recurse -Force -ErrorAction SilentlyContinue
    Send-AssociationsChanged
    Get-ChildItem -LiteralPath $dest -File -Filter 'install.ps1*' | Remove-Item -Force
    # anything the user put there stays
    if (-not (Get-ChildItem -LiteralPath $dest -Force)) { Remove-Item -LiteralPath $dest }
    Write-Host "Removed $name. The settings stay in $(Join-Path $env:APPDATA $name)."
    exit
}

if (-not $Source) { $Source = Join-Path $PSScriptRoot '..\target\release' }
# a missing file ends the script here, before anything has changed
'mvp.exe', 'libmpv-2.dll' | ForEach-Object { Get-Item -LiteralPath (Join-Path $Source $_) } | Out-Null
# an old one that runs can't be removed, and would write its settings where nobody looks any more
if (Get-Process -Name 'mpv-player', 'mvp-next' -ErrorAction SilentlyContinue | Where-Object Path -in $firstExe, $oldExe) { throw "$name Is Open. Close It First" }
if (Test-Path -LiteralPath $oldOnDesktop) { $Desktop = $true }
$files = Get-ChildItem -LiteralPath $Source -File | Where-Object Name -Match "^$ours$" | Where-Object { -not $PlayerOnly -or $_.Name -notmatch "^$ffmpeg$" }
if (-not (Test-Path -LiteralPath $dest)) { New-Item -ItemType Directory -Path $dest | Out-Null }
# they take up as much as the player
Remove-Leftovers
# the player itself comes last: its version says whether all of it has been done
Install-Files (@($files | Where-Object Name -NE 'mvp.exe' | ForEach-Object FullName) + $PSCommandPath + (Join-Path $Source 'mvp.exe'))
if ($PlayerOnly) { Get-ChildItem -LiteralPath $dest -File | Where-Object Name -Match "^$ffmpeg(\.\d+\.old|\.new)?$" | Remove-Item -Force }
Remove-Leftovers

$open = '"' + $exe + '" "%1"'
Write-RegValue "$classes\$progId" '(default)' 'Video File'
Write-RegValue "$classes\$progId\DefaultIcon" '(default)' ('"' + $exe + '",0')
Write-RegValue "$classes\$progId\shell\open\command" '(default)' $open
Write-RegValue $app 'FriendlyAppName' $name
Write-RegValue "$app\shell\open\command" '(default)' $open
Write-RegValue "$own\Capabilities" 'ApplicationName' $name
Write-RegValue "$own\Capabilities" 'ApplicationDescription' 'Minimal, Lightweight Video Player'
foreach ($ext in $extensions) {
    Write-RegValue "$classes\$ext\OpenWithProgids" $progId ''
    Write-RegValue "$app\SupportedTypes" $ext ''
    Write-RegValue "$own\Capabilities\FileAssociations" $ext $progId
}
# shell::open_default_apps opens the settings page by this name
Write-RegValue $registered 'mvp' 'Software\mvp\Capabilities'
Send-AssociationsChanged

# Saved over an older one, a shortcut keeps the name that has: "Mvp" would stay on the screen. Only a list of the folder tells how it
# is really written
foreach ($folder in (Split-Path $shortcut), (Split-Path $onDesktop) | Where-Object { Test-Path -LiteralPath $_ }) {
    Get-ChildItem -LiteralPath $folder -File -Filter "$name.lnk" | Where-Object Name -CNE "$name.lnk" | Rename-Item -NewName "$name.lnk" -ErrorAction SilentlyContinue
}
Save-Shortcut $shortcut
if ($Desktop -and (Split-Path $onDesktop) -ne $dest) { Save-Shortcut $onDesktop }

Write-RegValue $entry 'DisplayName' $name
Write-RegValue $entry 'DisplayIcon' $exe
Write-RegValue $entry 'DisplayVersion' (Get-Item -LiteralPath $exe).VersionInfo.ProductVersion
Write-RegValue $entry 'InstallLocation' $dest
$uninstaller = Join-Path $dest 'uninstall.exe'
$byScript = "powershell.exe -NoProfile -ExecutionPolicy Bypass -WindowStyle Hidden -File `"$script`" -Uninstall"
Write-RegValue $entry 'UninstallString' $(if (Test-Path -LiteralPath $uninstaller) { "`"$uninstaller`"" } else { $byScript })
Write-RegValue $entry 'EstimatedSize' ([int](($files | Measure-Object -Property Length -Sum).Sum / 1KB)) 'DWord'
foreach ($no in 'NoModify', 'NoRepair') { Write-RegValue $entry $no 1 'DWord' }

# the old ones go now that this one is there
if (Test-Path -LiteralPath $oldDest) {
    Get-ChildItem -LiteralPath $oldDest -File | Where-Object Name -Match "^($ours|mvp-next\.exe|install\.ps1)(\.\d+\.old|\.new)?$" | Remove-Item -Force
    if (-not (Get-ChildItem -LiteralPath $oldDest -Force)) { Remove-Item -LiteralPath $oldDest }
}
Remove-Item -LiteralPath $firstExe, $oldOnDesktop, (Join-Path $menu 'Mvp Next.lnk'), (Join-Path $menu 'Mvp Settings.lnk') -ErrorAction SilentlyContinue
foreach ($ext in $extensions) { Remove-ItemProperty -Path "$classes\$ext\OpenWithProgids" -Name $oldProgId -ErrorAction SilentlyContinue }
Remove-ItemProperty -Path $registered -Name 'mvp-next' -ErrorAction SilentlyContinue
Remove-Item -Path "$classes\Applications\mpv-player.exe", "$classes\Applications\mvp-next.exe", 'HKCU:\Software\mvp-next', (Join-Path (Split-Path $entry) 'mvp-next') -Recurse -Force -ErrorAction SilentlyContinue
# Windows remembers the default player by this name, and only the user can change that. So it stays, and means this one
if (Test-Path "$classes\$oldProgId") {
    Write-RegValue "$classes\$oldProgId\DefaultIcon" '(default)' ('"' + $exe + '",0')
    Write-RegValue "$classes\$oldProgId\shell\open\command" '(default)' $open
}
Send-AssociationsChanged

Write-Host "Installed to $dest, registered $($extensions.Count) video types, added $name to the Start menu."
if (Get-ChildItem -LiteralPath $dest -File -Filter '*.old') { Write-Host "Restart $name to use the new version." }
if (-not $Update) { Start-Process 'ms-settings:defaultapps?registeredAppUser=mvp' }
