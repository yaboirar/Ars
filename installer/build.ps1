param([string]$TargetDir, [string]$OutputDir, [switch]$SkipBuild, [string]$ModernPackage, [string]$ReleaseCertificateThumbprint, [string]$SignTool, [string]$FfmpegDir)
$ErrorActionPreference = 'Stop'
$repo = Split-Path -Parent $PSScriptRoot
if (-not $TargetDir) { $TargetDir = Join-Path $repo 'target' }
if (-not $OutputDir) { $OutputDir = Join-Path $repo 'dist' }
$TargetDir = [IO.Path]::GetFullPath($TargetDir)
$OutputDir = [IO.Path]::GetFullPath($OutputDir)
$env:CARGO_TARGET_DIR = $TargetDir
Push-Location $repo
try {
    if (-not $SkipBuild) {
        & cargo build --release --locked --workspace
        if ($LASTEXITCODE -ne 0) { throw 'Rust release build failed.' }
    }
    if (-not $FfmpegDir) {
        $FfmpegDir = Join-Path $TargetDir 'ffmpeg'
        & (Join-Path $PSScriptRoot 'ffmpeg.ps1') -Destination $FfmpegDir
    }
    $FfmpegDir = [IO.Path]::GetFullPath($FfmpegDir)
    $ffmpeg = @('ffmpeg.exe', 'ffprobe.exe', 'avcodec-63.dll', 'avdevice-63.dll', 'avfilter-12.dll', 'avformat-63.dll', 'avutil-61.dll', 'swresample-7.dll', 'swscale-10.dll', 'LICENSE.txt') |
        ForEach-Object { Get-Item -LiteralPath (Join-Path $FfmpegDir $_) }
    $version = [regex]::Match((Get-Content -LiteralPath Cargo.toml -Raw), '(?m)^version = "([^"]+)"').Groups[1].Value
    $app = Join-Path $TargetDir 'release\ars.exe'
    $shell = Join-Path $TargetDir 'release\ars_shell.dll'
    $maintenance = Join-Path $TargetDir 'release\ars-maintenance.exe'
    $broker = Join-Path $TargetDir 'release\ars-broker.exe'
    $aePlugin = Join-Path $TargetDir 'release\ars_ae.dll'
    $premierePlugin = Join-Path $TargetDir 'release\ars_premiere.dll'
    $premiereEffects = Join-Path $TargetDir 'release\ars_pr_fx.dll'
    $signArgs = @()
    if ($ReleaseCertificateThumbprint) {
        if ($env:ARS_INTEGRATION_CERT) { throw 'Do not set ARS_INTEGRATION_CERT for a signed release build.' }
        & (Join-Path $PSScriptRoot 'sign.ps1') -CertificateThumbprint $ReleaseCertificateThumbprint -ValidateOnly
        if (-not $SignTool) { $SignTool = (Get-Command signtool.exe -ErrorAction Stop).Source }
        $SignTool = (Resolve-Path -LiteralPath $SignTool).Path
        & (Join-Path $PSScriptRoot 'sign.ps1') -CertificateThumbprint $ReleaseCertificateThumbprint -SignTool $SignTool -Files @($app,$maintenance,$broker,$shell,$aePlugin,$premierePlugin,$premiereEffects)
        $signArgs = @("/DRELEASE_CERT=$ReleaseCertificateThumbprint", "/DSIGN_TOOL=$SignTool", "/DSIGN_SCRIPT=$(Join-Path $PSScriptRoot 'sign.ps1')", "/DSIGN_POWERSHELL=$((Get-Command powershell.exe).Source)")
    }
    $buildFiles = @($app, $shell, $maintenance, $broker, $aePlugin, $premierePlugin, $premiereEffects, (Join-Path $PSScriptRoot 'Ars.nsi'), (Join-Path $PSScriptRoot 'maintenance.nsh'), $PSCommandPath) + $ffmpeg.FullName
    $buildHashes = ($buildFiles | ForEach-Object { (Get-FileHash -LiteralPath $_ -Algorithm SHA256).Hash }) -join ':'
    $hasher = [Security.Cryptography.SHA256]::Create()
    try { $buildId = [BitConverter]::ToString($hasher.ComputeHash([Text.Encoding]::UTF8.GetBytes($buildHashes))).Replace('-', '').ToLowerInvariant() } finally { $hasher.Dispose() }
    $fileTime = (Get-Item -LiteralPath $app).LastWriteTimeUtc.ToFileTimeUtc()
    $buildArgs = @("/DAPP_BUILD_ID=$buildId", "/DAPP_FILE_TIME_HIGH=$($fileTime -shr 32)", "/DAPP_FILE_TIME_LOW=$($fileTime -band 0xffffffffL)")
    $signArgs += $buildArgs
    $hash = (Get-FileHash -LiteralPath $shell -Algorithm SHA256).Hash.Substring(0, 12).ToLowerInvariant()
    $generated = Join-Path $TargetDir 'installer'
    New-Item -ItemType Directory -Path $generated, $OutputDir -Force | Out-Null
    $unregister = Join-Path $generated 'unregister.nsh'
    $containers = [regex]::Matches((Get-Content -LiteralPath src\containers.rs -Raw), '\("([a-z0-9]+)", "[^"]+"\)') | ForEach-Object { $_.Groups[1].Value }
    if ($containers.Count -ne 26) { throw 'Unexpected container list; review installer registration.' }
    $containers | ForEach-Object { '!insertmacro UnregisterVideo ' + $_ } | Set-Content -LiteralPath $unregister -Encoding utf8
    $register = Join-Path $generated 'register.nsh'
    $containers | ForEach-Object { '!insertmacro RegisterVideo ' + $_ } | Set-Content -LiteralPath $register -Encoding utf8
    $output = Join-Path $OutputDir "Ars-Setup-$version.exe"
    $kb = [math]::Ceiling(((Get-Item $app).Length + (Get-Item $shell).Length + (Get-Item $aePlugin).Length + (Get-Item $premierePlugin).Length + (Get-Item $premiereEffects).Length + (Get-Item docs/licenses/dependency-licenses.md).Length + ($ffmpeg | Measure-Object -Property Length -Sum).Sum) / 1024)
    if (-not $ModernPackage) {
        $cachedIdentity = Join-Path $TargetDir 'modern-integration\Ars.identity.msix'
        if ((Test-Path -LiteralPath $cachedIdentity) -and (Get-AuthenticodeSignature -LiteralPath $cachedIdentity).SignerCertificate) {
            $ModernPackage = $cachedIdentity
        }
    }
    $modernArgs = @()
    if ($ModernPackage) {
        $ModernPackage = [IO.Path]::GetFullPath($ModernPackage)
        if (-not (Test-Path -LiteralPath $ModernPackage)) { throw 'Modern integration package is missing.' }
        if ($ReleaseCertificateThumbprint -and (Get-AuthenticodeSignature -LiteralPath $ModernPackage).SignerCertificate.Thumbprint -ne $ReleaseCertificateThumbprint) { throw 'Rebuild the Windows menu package using the same verified publisher certificate before a signed release.' }
        if (-not (Get-AuthenticodeSignature -LiteralPath $ModernPackage).SignerCertificate) { throw 'The modern integration package must be signed before it is bundled for installation.' }
        $zip = [IO.Compression.ZipFile]::OpenRead($ModernPackage)
        try {
            $reader = [IO.StreamReader]::new($zip.GetEntry('AppxManifest.xml').Open())
            try { [xml]$manifest = $reader.ReadToEnd() } finally { $reader.Dispose() }
        } finally { $zip.Dispose() }
        $class = $manifest.SelectSingleNode("//*[local-name()='Class' and @Id='B8A9BDB0-03E4-4F1A-BDEA-28654A8F7DB4']")
        if (-not $class -or $class.ParentNode.LocalName -ne 'ExeServer' -or $class.ParentNode.Executable -ne 'ars-broker.exe' -or $manifest.Package.Identity.Name -ne 'yaboirar.Ars' -or $manifest.Package.Identity.Version -ne ($version + '.0')) {
            throw 'Rebuild the identity package: its version or menu host does not match this application build.'
        }
        $itemTypes = $manifest.SelectNodes("//*[local-name()='ItemType']")
        if ($manifest.SelectSingleNode("//*[local-name()='ItemType' and @Type='*']") -or $itemTypes.Count -ne $containers.Count) {
            throw 'Rebuild the identity package: ItemType entries must match the supported video extensions.'
        }
        $modernArgs = @("/DMODERN_PACKAGE=$ModernPackage")
    }
    # A 32-bit makensis may not have the memory for the largest setting. The next one makes a
    # larger installer that is otherwise the same.
    foreach ($dictionary in 128, 64, 32) {
        & makensis.exe /V2 "/DDICT_MB=$dictionary" "/DAPP_VERSION=$version" "/DAPP_EXE=$app" "/DMAINTENANCE_EXE=$maintenance" "/DBROKER_EXE=$broker" "/DAE_PLUGIN=$aePlugin" "/DPREMIERE_PLUGIN=$premierePlugin" "/DPREMIERE_EFFECTS=$premiereEffects" "/DFFMPEG_DIR=$FfmpegDir" "/DSHELL_DLL=$shell" "/DSHELL_NAME=ars-shell-$hash.dll" "/DOUTPUT_FILE=$output" "/DUNREGISTER_INCLUDE=$unregister" "/DREGISTER_INCLUDE=$register" "/DINSTALLED_KB=$kb" @modernArgs @signArgs (Join-Path $PSScriptRoot 'Ars.nsi')
        if ($LASTEXITCODE -eq 0) { break }
    }
    if ($LASTEXITCODE -ne 0) { throw 'Installer build failed.' }
    if ($ReleaseCertificateThumbprint) {
        & (Join-Path $PSScriptRoot 'sign.ps1') -CertificateThumbprint $ReleaseCertificateThumbprint -SignTool $SignTool -Files @($output)
    }
    Get-Item -LiteralPath $output
} finally { Pop-Location }
