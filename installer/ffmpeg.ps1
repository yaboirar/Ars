# Puts the FFmpeg that ships inside the Windows downloads into $Destination: ffmpeg.exe, ffprobe.exe
# and its license. The address and checksum are the ones the app itself uses, so there is only one
# place to update them: src/media/install.rs.
param([Parameter(Mandatory)][string]$Destination)
$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
$repo = Split-Path -Parent $PSScriptRoot
$source = Get-Content -LiteralPath (Join-Path $repo 'src\media\install.rs') -Raw
$pinned = [regex]::Match($source, 'url: "(?<url>https://[^"]+\.zip)",\s*archive_name: "(?<name>[^"]+)",\s*pinned_sha256: Some\("(?<hash>[0-9a-f]{64})"\)')
if (-not $pinned.Success) { throw 'No pinned FFmpeg download found in src/media/install.rs.' }
$hash = $pinned.Groups['hash'].Value
$Destination = [IO.Path]::GetFullPath($Destination)
$stamp = Join-Path $Destination 'source.sha256'
$files = @('ffmpeg.exe', 'ffprobe.exe', 'LICENSE.txt', 'source.sha256') | ForEach-Object { Join-Path $Destination $_ }
if (-not ($files | Where-Object { -not (Test-Path -LiteralPath $_) }) -and (Get-Content -LiteralPath $stamp -Raw).Trim() -eq $hash) { return }

New-Item -ItemType Directory -Path $Destination -Force | Out-Null
$archive = Join-Path $Destination $pinned.Groups['name'].Value
Invoke-WebRequest -Uri $pinned.Groups['url'].Value -OutFile $archive -UseBasicParsing
if ((Get-FileHash -LiteralPath $archive -Algorithm SHA256).Hash -ne $hash) {
    Remove-Item -LiteralPath $archive -Force
    throw 'The FFmpeg download does not match its checksum.'
}
Add-Type -AssemblyName System.IO.Compression.FileSystem
$zip = [IO.Compression.ZipFile]::OpenRead($archive)
try {
    $wanted = @{ 'bin/ffmpeg.exe' = 'ffmpeg.exe'; 'bin/ffprobe.exe' = 'ffprobe.exe'; 'LICENSE' = 'LICENSE.txt' }
    foreach ($part in $wanted.Keys) {
        # Everything in the archive sits in one folder named after the version.
        $entry = $zip.Entries | Where-Object { $_.FullName -match "^[^/]+/$([regex]::Escape($part))$" } | Select-Object -First 1
        if (-not $entry) { throw "The FFmpeg download has no $part." }
        [IO.Compression.ZipFileExtensions]::ExtractToFile($entry, (Join-Path $Destination $wanted[$part]), $true)
    }
} finally { $zip.Dispose() }
Remove-Item -LiteralPath $archive -Force
Set-Content -LiteralPath $stamp -Value $hash -Encoding ascii
