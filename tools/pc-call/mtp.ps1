param([string]$Name = '', [string]$Dest = '', [switch]$List)
# The board's recordings through Windows' MTP shell: list them, or copy
# one (by name, or 'newest') into $Dest and wait until it is whole.
$shell = New-Object -ComObject Shell.Application
$pc = $shell.Namespace(17)
$board = $pc.Items() | Where-Object { $_.Name -eq 'Call Recorder' } | Select-Object -First 1
if (-not $board) { throw 'Call Recorder is not in This PC' }
$storage = $board.GetFolder.Items() | Select-Object -First 1
$files = @($storage.GetFolder.Items() | Sort-Object Name)
if ($List) { $files | ForEach-Object { "{0}`t{1}" -f $_.Name, $_.ExtendedProperty('System.Size') }; exit 0 }
$item = if ($Name -eq 'newest') { $files[-1] } else { $files | Where-Object { $_.Name -eq $Name } | Select-Object -First 1 }
if (-not $item) { throw "no $Name" }
New-Item -ItemType Directory -Force $Dest | Out-Null
$target = Join-Path $Dest $item.Name
$started = Get-Date
# 0x614: no progress, yes to all, no confirmation, no error UI.
$shell.Namespace((Resolve-Path $Dest).Path).CopyHere($item, 0x614)
$size = [int64]$item.ExtendedProperty('System.Size')
while (((Get-Date) - $started).TotalSeconds -lt 120) {
  if ((Test-Path $target) -and (Get-Item $target).Length -ge $size) { break }
  Start-Sleep -Milliseconds 200
}
$took = ((Get-Date) - $started).TotalSeconds
$got = if (Test-Path $target) { (Get-Item $target).Length } else { 0 }
"{0}: {1} of {2} bytes in {3:N1} s" -f $item.Name, $got, $size, $took
