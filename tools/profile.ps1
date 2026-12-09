# Final speed and memory check: starts Vertika with a timing trace, then
# walks through a few everyday situations and measures each one.
#
#   powershell -ExecutionPolicy Bypass -File tools\profile.ps1
#
# Writes profile-report.txt and profile-trace.txt next to vertika.exe.

# profile.bat may run this from a copy without a .ps1 name; it passes the folder.
$tools = if ($PSScriptRoot) { $PSScriptRoot } else { $env:VERTIKA_TOOLS.TrimEnd('\') }
$dir = Split-Path -Parent $tools
$exe = Join-Path $dir "vertika.exe"
$report = Join-Path $dir "profile-report.txt"
$measure = Join-Path $tools "measure.ps1"

if (Get-Process -Name vertika -ErrorAction SilentlyContinue) {
    Write-Host "Please close Vertika first, then run this again." -ForegroundColor Yellow
    exit 1
}

$env:VERTIKA_TRACE = Join-Path $dir "profile-trace.txt"
$t0 = Get-Date
$p = Start-Process -FilePath $exe -PassThru
while ($p.MainWindowHandle -eq 0 -and ((Get-Date) - $t0).TotalSeconds -lt 20) {
    Start-Sleep -Milliseconds 20
    $p.Refresh()
}
$window = ((Get-Date) - $t0).TotalMilliseconds
"Vertika profile, $(Get-Date -Format 'yyyy-MM-dd HH:mm')" | Set-Content $report
"Window appeared after {0:N0} ms (the F3 overlay shows the exact first-frame time)" -f $window | Add-Content $report

function Step($title, $instructions, $seconds) {
    Write-Host ""
    Write-Host $title -ForegroundColor Cyan
    Write-Host $instructions
    Read-Host "Press Enter here when ready, then do it for $seconds seconds"
    Write-Host "Measuring for $seconds seconds..."
    "" | Add-Content $report
    "== $title ==" | Add-Content $report
    "   ($([math]::Round(((Get-Date) - $t0).TotalSeconds, 1)) s after start)" | Add-Content $report
    & $measure -Seconds $seconds | Add-Content $report
    Write-Host "Done." -ForegroundColor Green
}

Step "1. Library, idle" "If Vertika reopened a chapter, press Esc until you see the library grid. Then don't touch it." 10
Step "2. Reading, holding the down arrow" "Open a chapter. After pressing Enter here, click into Vertika and hold the down arrow the whole time." 10
Step "3. Reading, idle" "Stay in the chapter and don't touch anything." 10
Step "4. Fast scrolling with the wheel or touchpad" "Scroll through the chapter quickly, up and down, the whole time." 10
Step "5. Browse tab" "Press Esc to the library, open Browse, pick a source and scroll through its covers the whole time." 10
Step "6. Library again, idle" "Go back to the Library tab and don't touch anything." 10

Write-Host ""
Write-Host "All done. You can close Vertika. Results are in $report" -ForegroundColor Green
