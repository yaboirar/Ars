# Puts the FFmpeg that ships inside the Windows downloads into $Destination: the two programs, the
# libraries that they and the player share, and the license. To update it, change these two lines.
# The last build of each month stays online for two years, the others only for two weeks.
param([Parameter(Mandatory)][string]$Destination)
$url = 'https://github.com/FFmpeg-Builds/FFmpeg-Builds/releases/download/autobuild-2026-12-25-12-42/ffmpeg-n9.1-60-g6e8d120833-win64-gpl-shared-9.1.zip'
$hash = '44a9442aef1c470442d1fbf93a0ed764ad72365a49dfa2994f9b4637dc59f9cc'
$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
$Destination = [IO.Path]::GetFullPath($Destination)
$stamp = Join-Path $Destination 'source.sha256'
if ((Test-Path -LiteralPath $stamp) -and (Get-Content -LiteralPath $stamp -Raw).Trim() -eq $hash) { return }

New-Item -ItemType Directory -Path $Destination -Force | Out-Null
$archive = Join-Path $Destination ($url -split '/')[-1]
if (-not (Test-Path -LiteralPath $archive)) { Invoke-WebRequest -Uri $url -OutFile $archive -UseBasicParsing }
if ((Get-FileHash -LiteralPath $archive -Algorithm SHA256).Hash -ne $hash) {
    Remove-Item -LiteralPath $archive -Force
    throw 'The FFmpeg download does not match its checksum.'
}
Add-Type -AssemblyName System.IO.Compression.FileSystem
$zip = [IO.Compression.ZipFile]::OpenRead($archive)
try {
    # Everything in the archive sits in one folder named after the version.
    $wanted = $zip.Entries | Where-Object { $_.FullName -match '^[^/]+/(bin/(ffmpeg\.exe|ffprobe\.exe|[^/]+\.dll)|LICENSE\.txt)$' }
    if (@($wanted).Count -ne 10) { throw 'The FFmpeg download does not have the expected parts.' }
    foreach ($entry in $wanted) {
        [IO.Compression.ZipFileExtensions]::ExtractToFile($entry, (Join-Path $Destination $entry.Name), $true)
    }
} finally { $zip.Dispose() }
Remove-Item -LiteralPath $archive -Force
Set-Content -LiteralPath $stamp -Value $hash -Encoding ascii
