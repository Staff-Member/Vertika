# Starts Vertika once per GPU backend / GPU choice, waits for it to settle,
# and records its idle memory, so the cheapest combination can be picked.
#
#   powershell -ExecutionPolicy Bypass -File tools\measure-backends.ps1 [chapter]
#
# With a chapter path, each run opens it (memory then includes visible pages).

param([string]$Chapter = "", [int]$Settle = 8)

$exe = Join-Path (Split-Path $PSScriptRoot -Parent) "vertika.exe"
if (-not (Test-Path $exe)) { $exe = Join-Path $PSScriptRoot "vertika.exe" }
if (-not (Test-Path $exe)) { Write-Error "vertika.exe not found next to the tools folder"; exit 1 }

$combos = @(
    @{ Backend = "dx12";   Power = "low"  },
    @{ Backend = "dx12";   Power = "high" },
    @{ Backend = "vulkan"; Power = "low"  },
    @{ Backend = "vulkan"; Power = "high" }
)

"{0,-8} {1,-5} {2,12} {3,12} {4,10} {5,10}  {6}" -f "backend", "gpu", "working MB", "private MB", "GPU ded", "GPU shr", "note"
foreach ($c in $combos) {
    $env:WGPU_BACKEND = $c.Backend
    $env:WGPU_POWER_PREF = $c.Power
    $argList = @()
    if ($Chapter) { $argList = @("`"$Chapter`"") }
    $p = if ($argList) { Start-Process $exe -ArgumentList $argList -PassThru } else { Start-Process $exe -PassThru }
    Start-Sleep -Seconds $Settle
    $p.Refresh()
    if ($p.HasExited) {
        "{0,-8} {1,-5} {2,12} {3,12} {4,10} {5,10}  {6}" -f $c.Backend, $c.Power, "-", "-", "-", "-", "failed to start"
        continue
    }
    $ded = 0; $shr = 0
    try {
        $ded = ((Get-Counter "\GPU Process Memory(pid_$($p.Id)_*)\Dedicated Usage" -ErrorAction Stop).CounterSamples | Measure-Object CookedValue -Sum).Sum
        $shr = ((Get-Counter "\GPU Process Memory(pid_$($p.Id)_*)\Shared Usage" -ErrorAction Stop).CounterSamples | Measure-Object CookedValue -Sum).Sum
    } catch { }
    "{0,-8} {1,-5} {2,12:N1} {3,12:N1} {4,10:N1} {5,10:N1}" -f $c.Backend, $c.Power, ($p.WorkingSet64 / 1MB), ($p.PrivateMemorySize64 / 1MB), ($ded / 1MB), ($shr / 1MB)
    Stop-Process -Id $p.Id -Force
    Start-Sleep -Seconds 1
}
Remove-Item Env:WGPU_BACKEND, Env:WGPU_POWER_PREF -ErrorAction SilentlyContinue
