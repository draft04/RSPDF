$ErrorActionPreference='Stop'
Add-Type -AssemblyName System.Runtime.WindowsRuntime
$null=[Windows.Data.Pdf.PdfDocument,Windows.Data.Pdf,ContentType=WindowsRuntime]
$null=[Windows.Storage.StorageFile,Windows.Storage,ContentType=WindowsRuntime]
$null=[Windows.Storage.Streams.InMemoryRandomAccessStream,Windows.Storage.Streams,ContentType=WindowsRuntime]
$null=[Windows.Graphics.Imaging.BitmapEncoder,Windows.Graphics.Imaging,ContentType=WindowsRuntime]
$methods=[System.WindowsRuntimeSystemExtensions].GetMethods() | Where-Object { $_.Name -eq 'AsTask' -and $_.GetParameters().Count -eq 1 }
$out=[Console]::OpenStandardOutput()
function Send-Status([uint32]$kind,[uint32]$first=0,[uint32]$second=0){
 $bytes=[byte[]]::new(12)
 [BitConverter]::GetBytes($kind).CopyTo($bytes,0)
 [BitConverter]::GetBytes($first).CopyTo($bytes,4)
 [BitConverter]::GetBytes($second).CopyTo($bytes,8)
 $out.Write($bytes,0,12)
 $out.Flush()
}
function Get-Cause($record){
 $cause=$record.Exception
 while($cause -is [System.Management.Automation.MethodInvocationException] -and $cause.InnerException){$cause=$cause.InnerException}
 return $cause
}
function Wait-Result($op,[type]$t){
 $m=$methods | Where-Object { $_.GetParameters()[0].ParameterType.Name -eq 'IAsyncOperation`1' }
 $m.MakeGenericMethod($t).Invoke($null,@($op)).GetAwaiter().GetResult()
}
try {
 try {
  $f=Wait-Result ([Windows.Storage.StorageFile]::GetFileFromPathAsync($env:RSPDF_PATH)) ([Windows.Storage.StorageFile])
 } catch {
  Send-Status 4
  exit 0
 }
 try {
  $pdf=Wait-Result ([Windows.Data.Pdf.PdfDocument]::LoadFromFileAsync($f)) ([Windows.Data.Pdf.PdfDocument])
 } catch {
  $hr=('{0:X8}' -f (Get-Cause $_).HResult)
  if($hr -eq '80048040'){Send-Status 3; exit 0}
  if($hr -match '^800700(02|03|05|1F|20|21)$'){Send-Status 4; exit 0}
  Send-Status 2
  exit 0
 }
 $count=[uint32]$pdf.PageCount
 if($count -eq 0){Send-Status 2; exit 0}
 $requested=[uint32]$env:RSPDF_PAGE
 $kind=0
 $page=$requested
 if($requested -ge $count){$kind=1; $page=$count-1}
 try {
  $pg=$pdf.GetPage($page)
  $o=[Windows.Data.Pdf.PdfPageRenderOptions]::new()
  $o.BitmapEncoderId=[Windows.Graphics.Imaging.BitmapEncoder]::BmpEncoderId
  $w=[double]$pg.Size.Width; $h=[double]$pg.Size.Height
  if([double]::IsNaN($w) -or [double]::IsInfinity($w) -or [double]::IsNaN($h) -or [double]::IsInfinity($h) -or $w -le 0 -or $h -le 0){throw 'Invalid dimensions'}
  $ratio=$h/$w
  if([double]::IsNaN($ratio) -or [double]::IsInfinity($ratio) -or $ratio -le 0){throw 'Invalid dimensions'}
  $byHeight=[Math]::Floor(4000.0/$ratio)
  if($byHeight -lt 1){$byHeight=1}
  $byPixels=[Math]::Floor([Math]::Sqrt(5600000.0/$ratio))
  if($byPixels -lt 1){$byPixels=1}
  $width=[Math]::Floor([Math]::Min([double]$env:RSPDF_WIDTH,[Math]::Min($byHeight,$byPixels)))
  if($width -lt 1){throw 'Invalid dimensions'}
  $height=[Math]::Round($width*$ratio,[MidpointRounding]::AwayFromZero)
  if($height -lt 1){$height=1}
  if($height -gt 4000){throw 'Invalid dimensions'}
  # Windows.Data.Pdf scales output pixels by system DPI. The reader passes the live desktop DPI;
  # direct script callers without that value retain the registry fallback.
  $dpi=0
  $null=[int]::TryParse($env:RSPDF_SYSTEM_DPI,[ref]$dpi)
  if($dpi -le 0){$dpi=[int](Get-ItemProperty 'HKCU:\Control Panel\Desktop\WindowMetrics' -ErrorAction SilentlyContinue).AppliedDPI}
  if($dpi -le 0){$dpi=96}
  $scaled=[Math]::Floor($width*96.0/$dpi)
  if($scaled -lt 1){$scaled=1}
  $m=$methods | Where-Object { $_.GetParameters()[0].ParameterType.Name -eq 'IAsyncAction' }
  for($attempt=1; $attempt -le 2; $attempt++){
   $s=[Windows.Storage.Streams.InMemoryRandomAccessStream]::new()
   $bitmap=$null
   try {
    $o.DestinationWidth=[uint32]$scaled
    $null=$m.Invoke($null,@($pg.RenderToStreamAsync($s,$o))).GetAwaiter().GetResult()
    $s.Seek(0)
    $bitmap=[System.IO.WindowsRuntimeStreamExtensions]::AsStreamForRead($s)
    $bmpHeader=[byte[]]::new(54)
    $read=0
    while($read -lt $bmpHeader.Length){
     $part=$bitmap.Read($bmpHeader,$read,$bmpHeader.Length-$read)
     if($part -eq 0){throw 'Incomplete bitmap header'}
     $read+=$part
    }
    if($bmpHeader[0] -ne 0x42 -or $bmpHeader[1] -ne 0x4d){throw 'Invalid bitmap signature'}
    $actualWidth=[BitConverter]::ToInt32($bmpHeader,18)
    $actualHeight=[BitConverter]::ToInt32($bmpHeader,22)
    if($actualWidth -le 0 -or $actualHeight -le 0){throw 'Invalid bitmap dimensions'}
    $pixels=[double]$actualWidth*$actualHeight
    $bounded=$actualWidth -le 1400 -and $actualHeight -le 4000 -and $pixels -le 5600000
    $nearRequested=[Math]::Abs($actualWidth-$width) -le 1
    # A launcher or compatibility setting can change WinRT's effective scaling.
    # Correct from the actual bitmap once, and never request above the original target.
    $ratioWidth=$width/$actualWidth
    $ratioHeight=4000.0/$actualHeight
    $ratioPixels=[Math]::Sqrt(5600000.0/$pixels)
    $adjusted=[Math]::Floor($scaled*[Math]::Min($ratioWidth,[Math]::Min($ratioHeight,$ratioPixels)))
    $adjusted=[Math]::Max(1,[Math]::Min($width,$adjusted))
    if($env:RSPDF_TRACE_STARTUP -eq '1'){
     [Console]::Error.WriteLine("rspdf-raster,$attempt,$dpi,$width,$scaled,$actualWidth,$actualHeight,$bounded")
    }
    if($bounded -and ($nearRequested -or $adjusted -eq $scaled -or $attempt -eq 2)){
     $header=[byte[]]::new(12)
     [BitConverter]::GetBytes([uint32]$kind).CopyTo($header,0)
     [BitConverter]::GetBytes($count).CopyTo($header,4)
     [BitConverter]::GetBytes([uint32]$page).CopyTo($header,8)
     $out.Write($header,0,12)
     $out.Write($bmpHeader,0,$bmpHeader.Length)
     $bitmap.CopyTo($out)
     $out.Flush()
     exit 0
    }
    if($adjusted -eq $scaled){throw 'Bitmap exceeds raster bounds'}
    $scaled=$adjusted
   } finally {
    if($null -ne $bitmap){$bitmap.Dispose()}
    $s.Dispose()
   }
  }
  throw 'Bitmap exceeds raster bounds after scaling'
 } catch {
  $hr=('{0:X8}' -f (Get-Cause $_).HResult)
  if($hr -eq '80004004' -or $hr -eq '800704C7'){Send-Status 6; exit 0}
  Send-Status 5
  exit 0
 } finally {
  if($null -ne $pg){$pg.Dispose()}
 }
} catch {
 Send-Status 5
 exit 0
}
