# Measures Vertika's memory, GPU memory and CPU use on Windows.
#
#   powershell -ExecutionPolicy Bypass -File measure.ps1            # one idle sample
#   powershell -ExecutionPolicy Bypass -File measure.ps1 -Seconds 30
#
# Run it while Vertika is open. It reports the whole process tree (Vertika
# starts no helper processes in Phase 1, so this should be one process).

param([int]$Seconds = 10)

$root = Get-Process -Name vertika -ErrorAction SilentlyContinue | Select-Object -First 1
if (-not $root) { Write-Error "Vertika is not running."; exit 1 }

function Get-Tree($id) {
    $id
    Get-CimInstance Win32_Process -Filter "ParentProcessId = $id" | ForEach-Object { Get-Tree $_.ProcessId }
}
$ids = @(Get-Tree $root.Id)

function Get-GpuMB($ids, $kind) {
    $total = 0
    foreach ($id in $ids) {
        try {
            $samples = (Get-Counter "\GPU Process Memory(pid_$($id)_*)\$kind Usage" -ErrorAction Stop).CounterSamples
            $total += ($samples | Measure-Object CookedValue -Sum).Sum
        } catch { }
    }
    [math]::Round($total / 1MB, 1)
}

$procs = $ids | ForEach-Object { Get-Process -Id $_ -ErrorAction SilentlyContinue }
$cpuStart = ($procs | ForEach-Object { $_.TotalProcessorTime.TotalMilliseconds } | Measure-Object -Sum).Sum
Start-Sleep -Seconds $Seconds
$procs = $ids | ForEach-Object { Get-Process -Id $_ -ErrorAction SilentlyContinue }
$cpuEnd = ($procs | ForEach-Object { $_.TotalProcessorTime.TotalMilliseconds } | Measure-Object -Sum).Sum
$cores = [Environment]::ProcessorCount

"Processes:"
foreach ($p in $procs) {
    "  {0,-16} pid {1,-7} working set {2,7:N1} MB   private {3,7:N1} MB" -f $p.ProcessName, $p.Id, ($p.WorkingSet64 / 1MB), ($p.PrivateMemorySize64 / 1MB)
}
"Total working set : {0:N1} MB" -f (($procs | Measure-Object WorkingSet64 -Sum).Sum / 1MB)
"Total private     : {0:N1} MB   (Task Manager 'Memory' column is close to private working set)" -f (($procs | Measure-Object PrivateMemorySize64 -Sum).Sum / 1MB)
"GPU dedicated     : {0} MB" -f (Get-GpuMB $ids "Dedicated")
"GPU shared        : {0} MB" -f (Get-GpuMB $ids "Shared")
"CPU over {0}s      : {1:N2}% of the whole machine ({2:N0} ms CPU time)" -f $Seconds, (100 * ($cpuEnd - $cpuStart) / ($Seconds * 1000 * $cores)), ($cpuEnd - $cpuStart)
