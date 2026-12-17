# Downloads the Foundry Local runtime plus matching ONNX Runtime / GenAI into native\, and
# the static sherpa-onnx libraries into native\sherpa\ (for SHERPA_ONNX_ARCHIVE_DIR).
# Windows counterpart of fetch-native.sh; keep the versions in sync.
$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'  # the progress bar slows Invoke-WebRequest down a lot

$Foundry = '2.5.0'
$Ort = '1.32.0'
$GenAI = '0.20.0'
$Sherpa = '2.0.4'
$SherpaArchive = "sherpa-onnx-v$Sherpa-win-x64-static-MT-Release-lib.tar.bz2"
$SherpaSha256 = 'e20324f24f74efd6977b7b17bd21f0304e019c49f57f03fc81b40302c29a2be3'
$Rid = if ($env:RID) { $env:RID } else { 'win-x64' }

$Dir = Join-Path (Split-Path $PSScriptRoot -Parent) 'native'
$NuGet = 'https://api.nuget.org/v3-flatcontainer'

Add-Type -AssemblyName System.IO.Compression.FileSystem
if (Test-Path $Dir) { Remove-Item -Recurse -Force $Dir }
New-Item -ItemType Directory -Force $Dir | Out-Null

function Fetch($Id, $Version) {
    $tmp = New-TemporaryFile
    Write-Host "Downloading $Id $Version ..."
    Invoke-WebRequest "$NuGet/$Id/$Version/$Id.$Version.nupkg" -OutFile $tmp
    $zip = [IO.Compression.ZipFile]::OpenRead($tmp)
    try {
        foreach ($entry in $zip.Entries) {
            if ($entry.FullName -like "runtimes/$Rid/native/*" -and $entry.Name) {
                [IO.Compression.ZipFileExtensions]::ExtractToFile($entry, (Join-Path $Dir $entry.Name), $true)
            }
        }
    } finally {
        $zip.Dispose()
        Remove-Item $tmp
    }
}

Fetch 'microsoft.ai.foundry.local.runtime' $Foundry
Fetch 'microsoft.ml.onnxruntime' $Ort
Fetch 'microsoft.ml.onnxruntimegenai.foundry' $GenAI

Write-Host "Downloading $SherpaArchive ..."
$SherpaDir = Join-Path $Dir 'sherpa'
New-Item -ItemType Directory -Force $SherpaDir | Out-Null
$SherpaPath = Join-Path $SherpaDir $SherpaArchive
Invoke-WebRequest "https://github.com/k2-fsa/sherpa-onnx/releases/download/v$Sherpa/$SherpaArchive" -OutFile $SherpaPath
if ((Get-FileHash $SherpaPath -Algorithm SHA256).Hash -ne $SherpaSha256) {
    Remove-Item $SherpaPath
    throw "Checksum mismatch: $SherpaArchive"
}
Get-ChildItem $Dir
