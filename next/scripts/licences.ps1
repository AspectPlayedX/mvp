# Writes licences.txt, which goes into every download: what MVP is made with, and under which terms. Run it again when Cargo.lock
# has changed. -Gpl names a file with the text of the GNU General Public License, version 3 (https://www.gnu.org/licenses/gpl-3.0.txt).
param([Parameter(Mandatory)][string]$Gpl)
$ErrorActionPreference = 'Stop'

$next = Split-Path $PSScriptRoot
$crates = @{}
Push-Location $next
try {
    foreach ($target in 'x86_64-pc-windows-msvc', 'x86_64-unknown-linux-gnu', 'aarch64-apple-darwin') {
        cargo fetch --locked --target $target
        $all = cargo metadata --format-version 1 --locked --filter-platform $target | Out-String | ConvertFrom-Json
        if ($LASTEXITCODE) { throw "cargo metadata failed for $target" }
        $packages = @{}; foreach ($package in $all.packages) { $packages[$package.id] = $package }
        $nodes = @{}; foreach ($node in $all.resolve.nodes) { $nodes[$node.id] = $node }
        # what ends up in the programs: not what only builds or tests them, and no macros
        $seen = @{}; $left = [Collections.Generic.Stack[string]]::new([string[]]$all.workspace_members)
        while ($left.Count) {
            $id = $left.Pop(); $package = $packages[$id]
            if ($seen[$id] -or ($package.targets | Where-Object { $_.kind -contains 'proc-macro' })) { continue }
            $seen[$id] = $true
            # glutin-winit comes from here and is still somebody else's
            if ($id -notin $all.workspace_members) { $crates[$id] = $package }
            foreach ($needed in $nodes[$id].deps) { if ($needed.dep_kinds | Where-Object { -not $_.kind }) { $left.Push($needed.pkg) } }
        }
    }
} finally { Pop-Location }

# the same text goes in once, under the names of all who use it; where there is a choice of licences, the MIT one is taken
$texts = [ordered]@{}; $bare = @()
foreach ($crate in $crates.Values | Sort-Object name, version) {
    $folder = Split-Path $crate.manifest_path
    $files = Get-ChildItem -LiteralPath $folder -File | Where-Object Name -Match '^(licen[sc]e|copying|copyright|notice|unlicense)'
    # those of fonts lie beside them
    if (-not $files) { $files = Get-ChildItem -LiteralPath $folder -File -Recurse | Where-Object Name -Match '^(OFL|UFL|.*licen[sc]e.*)\.txt$' }
    $mit = $files | Where-Object Name -Match 'mit'
    if ($mit -and $crate.license -match '\bMIT\b' -and $crate.license -notmatch '\bAND\b') { $files = @($mit) + @($files | Where-Object Name -Match '^notice') }
    if (-not $files) { $bare += $crate }
    foreach ($file in $files) {
        $text = [IO.File]::ReadAllText($file.FullName).Replace("`r", '').Trim()
        $key = $text -replace '\s+', ' '
        if (-not $texts.Contains($key)) { $texts[$key] = @{ text = $text; names = @() } }
        $texts[$key].names += "$($crate.name) $($crate.version)"
    }
}

$line = '-' * 78
$out = @(
    'MVP is free software under the GNU General Public License, version 3; its text is at the end of this file. It comes without any',
    'warranty. Its source code: https://github.com/AspectPlayedX/mvp', '',
    'MVP is made with the work of others. This file names it, with the terms it comes under.', '', $line, 'mpv and FFmpeg', $line, '',
    'The downloads for Windows and macOS contain mpv (libmpv) and FFmpeg with the libraries built into them. Those builds are under the',
    'GNU General Public License, version 3 or later; its text is at the end of this file. MVP changes nothing in them. Their source code:', '',
    '    mpv                       https://github.com/mpv-player/mpv',
    '    mpv, build for Windows    https://github.com/shinchiro/mpv-winbuild-cmake',
    '    FFmpeg                    https://ffmpeg.org/download.html',
    '    FFmpeg, build for Windows https://github.com/BtbN/FFmpeg-Builds',
    '    both, builds for macOS    https://github.com/Homebrew/homebrew-core', '',
    'The page of each release says which versions it contains. The one for Linux uses those of the system.', '',
    $line, 'ANGLE', $line, '',
    'The download for Windows contains ANGLE (libGLESv2.dll), as it comes with Electron, with the libraries built into it. MVP changes',
    'nothing in it. Its source code: https://chromium.googlesource.com/angle/angle', '',
    'Abseil and the headers of Vulkan, which are in it too, come under the Apache License, version 2.0. Its text is further below.', '',
    [IO.File]::ReadAllText((Join-Path $PSScriptRoot 'angle.txt')).Replace("`r", '').TrimEnd(), '',
    $line, 'Rust libraries', $line, '', 'Built into MVP on one system or another. Those without a text of their own below come under the licence named here:', '')
$out += $bare | ForEach-Object { "    $($_.name) $($_.version), $($_.license), $($_.repository)" }
foreach ($one in $texts.Values) {
    $names = (($one.names | Select-Object -Unique) -join ', ') -replace '(.{60,}?, )', "`$1`n" -replace ' (?=\n)'
    $out += '', $line, $names, $line, '', $one.text
}
$out += '', $line, 'GNU General Public License, version 3', $line, '', [IO.File]::ReadAllText((Resolve-Path $Gpl)).Replace("`r", '').TrimEnd(), ''
[IO.File]::WriteAllText((Join-Path $PSScriptRoot 'licences.txt'), ($out -join "`n"))
Write-Host "$($crates.Count) libraries, $($texts.Count) texts"
