param([string]$ImagePath, [string]$Language = 'es-ES', [switch]$ListLanguages)
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.Runtime.WindowsRuntime
$asTaskGeneric = ([System.WindowsRuntimeSystemExtensions].GetMethods() | Where-Object {
    $_.Name -eq 'AsTask' -and $_.GetParameters().Count -eq 1 -and
    $_.GetParameters()[0].ParameterType.Name -eq 'IAsyncOperation`1'
})[0]
function Await($operation, $type) {
    $task = $asTaskGeneric.MakeGenericMethod($type).Invoke($null, @($operation))
    $task.Wait(-1) | Out-Null
    $task.Result
}
function Encode([string]$text) {
    return [System.Convert]::ToBase64String([System.Text.Encoding]::UTF8.GetBytes($text))
}
$null = [Windows.Storage.StorageFile,Windows.Storage,ContentType=WindowsRuntime]
$null = [Windows.Graphics.Imaging.BitmapDecoder,Windows.Graphics,ContentType=WindowsRuntime]
$null = [Windows.Media.Ocr.OcrEngine,Windows.Foundation,ContentType=WindowsRuntime]
$null = [Windows.Globalization.Language,Windows.Globalization,ContentType=WindowsRuntime]
if ($ListLanguages) {
    foreach ($available in [Windows.Media.Ocr.OcrEngine]::AvailableRecognizerLanguages) {
        Write-Output $available.LanguageTag
    }
    exit 0
}
$file = Await ([Windows.Storage.StorageFile]::GetFileFromPathAsync((Resolve-Path $ImagePath).Path)) ([Windows.Storage.StorageFile])
$stream = Await ($file.OpenAsync([Windows.Storage.FileAccessMode]::Read)) ([Windows.Storage.Streams.IRandomAccessStream])
$decoder = Await ([Windows.Graphics.Imaging.BitmapDecoder]::CreateAsync($stream)) ([Windows.Graphics.Imaging.BitmapDecoder])
$bitmap = Await ($decoder.GetSoftwareBitmapAsync()) ([Windows.Graphics.Imaging.SoftwareBitmap])
$lang = New-Object Windows.Globalization.Language $Language
$engine = [Windows.Media.Ocr.OcrEngine]::TryCreateFromLanguage($lang)
if ($null -eq $engine) { throw "OCR language unavailable: $Language" }
$result = Await ($engine.RecognizeAsync($bitmap)) ([Windows.Media.Ocr.OcrResult])
$lineCount = 0
$wordCount = 0
foreach ($line in $result.Lines) {
    $lineCount++
    foreach ($word in $line.Words) { $wordCount++ }
}
$inv = [System.Globalization.CultureInfo]::InvariantCulture
Write-Output ("RSPDFOCR 2 {0} {1} {2} {3}" -f $decoder.PixelWidth, $decoder.PixelHeight, $lineCount, $wordCount)
foreach ($line in $result.Lines) {
    Write-Output ("L {0}" -f (Encode $line.Text))
    foreach ($word in $line.Words) {
        $r = $word.BoundingRect
        Write-Output ("W {0} {1} {2} {3} {4}" -f (Encode $word.Text), $r.X.ToString('F2', $inv), $r.Y.ToString('F2', $inv), $r.Width.ToString('F2', $inv), $r.Height.ToString('F2', $inv))
    }
}
