# Makes target\release\MVP-Setup.exe: the setup program with the player, libmpv, ANGLE, ffmpeg, install.ps1 and licences.txt in it.
# libmpv-2.dll and libGLESv2.dll have to be in target\release.
# -Ffmpeg names a folder with ffmpeg.exe and ffprobe.exe, and the DLLs beside them if it is a shared build, which is much smaller.
param([Parameter(Mandatory)][string]$Ffmpeg)
$ErrorActionPreference = 'Stop'

$next = Split-Path $PSScriptRoot
# installed players go by the tag of a release: one that differs from what is built in here would be offered to them for ever
$version = [regex]::Match((Get-Content -Raw (Join-Path $next 'player\Cargo.toml')), '(?m)^version = "([^"]+)"').Groups[1].Value
$here = git -C $next tag --points-at HEAD | Where-Object { $_ -match '^v?\d+(\.\d+)+$' } | ForEach-Object { $_.TrimStart('v') }
if ($here -and $version -notin $here) { throw "The tag says $here, player\Cargo.toml $version" }
if (-not $here -and (git -C $next tag --list $version)) { Write-Warning "$version is out already: raise the version in player\Cargo.toml" }
# where cargo builds, which may be told to do that elsewhere
$target = [IO.Path]::Combine($next, $(if ($env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR } else { 'target' }))
$release = Join-Path $target 'release'
# a program names the sources it was made from where it says what went wrong: not with the folders of whoever builds it. And Microsoft's
# C library goes into it: Windows doesn't come with VCRUNTIME140.dll, and without that not even the setup program would start
$flags = $env:CARGO_ENCODED_RUSTFLAGS
$env:CARGO_ENCODED_RUSTFLAGS = @(@("$env:USERPROFILE=~", "$target=target", "$next=next") | ForEach-Object { "--remap-path-prefix=$_" }; '-Ctarget-feature=+crt-static') -join [char]0x1f
Push-Location $next
try { cargo build --release -p player -p egl -p setup; if ($LASTEXITCODE) { throw 'The build failed' } } finally { Pop-Location; $env:CARGO_ENCODED_RUSTFLAGS = $flags }

$files = @('mvp.exe', 'libmpv-2.dll', 'libEGL.dll', 'libGLESv2.dll' | ForEach-Object { Get-Item -LiteralPath (Join-Path $release $_) })
$files += 'ffmpeg.exe', 'ffprobe.exe' | ForEach-Object { Get-Item -LiteralPath (Join-Path $Ffmpeg $_) }
# keep in step with $ffmpeg in install.ps1
$files += Get-ChildItem -LiteralPath $Ffmpeg -File | Where-Object Name -Match '^(avcodec|avdevice|avfilter|avformat|avutil|postproc|swresample|swscale)-\d+\.dll$'
$files += 'install.ps1', 'licences.txt' | ForEach-Object { Get-Item -LiteralPath (Join-Path $PSScriptRoot $_) }

# the one that licences.txt speaks of, from Electron 43.10.1: other programs on this PC have some of their own
$angle = 'BE35BFEF1E527EC3FDA08F5C1FD8D88CDACFC5074C044742E7D70B5134581AF8'
if ((Get-FileHash -LiteralPath (Join-Path $release 'libGLESv2.dll')).Hash -ne $angle) { throw 'libGLESv2.dll is not the one of Electron 43.10.1' }
# whoever builds these has Microsoft's libraries, so nothing here would tell that somebody else lacks them
foreach ($file in @($files.FullName -match '\.(exe|dll)$') + (Join-Path $release 'setup-stub.exe')) {
    if ([Text.Encoding]::ASCII.GetString([IO.File]::ReadAllBytes($file)) -match '(?i)\b(vcruntime|msvcp)\d+(_\d+)?\.dll') { throw "$file needs $($Matches[0])" }
}

# does ffmpeg start with nothing but these beside it? A newer one may need a DLL that isn't in the list
# what is started from here inherits this: fail at once, without a message box that waits for somebody
Add-Type -Namespace Win32 -Name Errors -MemberDefinition '[DllImport("kernel32.dll")] public static extern uint SetErrorMode(uint mode);'
[Win32.Errors]::SetErrorMode(1) | Out-Null
$alone = Join-Path ([IO.Path]::GetTempPath()) "mvp-pack-$PID"
New-Item -ItemType Directory -Path $alone | Out-Null
try {
    $files | Copy-Item -Destination $alone
    foreach ($tool in 'ffmpeg.exe', 'ffprobe.exe') {
        $ran = Start-Process (Join-Path $alone $tool) '-version' -WorkingDirectory $alone -WindowStyle Hidden -Wait -PassThru
        if ($ran.ExitCode) { throw "$tool doesn't start: a DLL is missing from the list above" }
    }
} finally { Remove-Item -LiteralPath $alone -Recurse -Force }

$setup = Join-Path $release 'MVP-Setup.exe'
$arguments = @('--pack', $setup) + $files.FullName | ForEach-Object { '"' + $_ + '"' }
$packed = Start-Process (Join-Path $release 'setup-stub.exe') $arguments -Wait -PassThru
if ($packed.ExitCode) { throw 'Packing failed' }
Write-Host "The tag for the release: $version"
Write-Host ('{0}: {1:N0} MB, from {2:N0} MB' -f $setup, ((Get-Item $setup).Length / 1MB), (($files | Measure-Object Length -Sum).Sum / 1MB))
