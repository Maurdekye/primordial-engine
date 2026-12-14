# Windows candidate and tier 2 crash evidence (windows-x64 only): a crash dump of any
# process that dies on an unhandled exception, the crashing thread's stack read from it, and the machine's commit
# charge sampled while the checks run. For @ticket:primordial-engine/windows-pe-app-release-lib-occasionally-dies-wit:
# pe-app's release lib once died with "thread 'pe-net' has overflowed its stack" and 0xc0000005, and once with
# 0xc0000005 alone. A thread's stack also fails when the machine can't commit its next page, so the samples tell a
# shallow stack with commit at its limit (memory) from a deep one (a runaway path).
#
#   ci_crash_watch.ps1 start   -Out <log folder> -Dumps <dump folder>   WER LocalDumps on, the sampler started
#   ci_crash_watch.ps1 stop    -Out <log folder>                       the sampler stopped, its peak printed
#   ci_crash_watch.ps1 analyze -Out <log folder> -Dumps <dump folder>   each dump's crashing stack, by cdb
#   ci_crash_watch.ps1 scan    -Dumps <dump folder>                     refuse dumps holding token-shaped strings
#   ci_crash_watch.ps1 sample  -Out <log folder>                        (the sampler itself, started by start)
#   ci_crash_watch.ps1 errmode                                          this process's error mode (as inherited)
#
# analyze writes `missing=true` to $GITHUB_OUTPUT when there's no cdb, and scan writes `clean=true` when no dump holds
# a token-shaped string: only candidate minidumps can be uploaded (1 day), and only then. Full dumps stay on the runner.
#
# A process whose error mode has SEM_NOGPFAULTERRORBOX (0x2) gets no WER handling when it crashes, so no LocalDumps
# dump, and a child inherits its parent's error mode. scripts/ci_crash_run.ps1 clears that bit and runs a program,
# so it and its children crash into WER.
param(
    [Parameter(Mandatory = $true, Position = 0)][ValidateSet('start', 'stop', 'analyze', 'scan', 'sample', 'errmode', 'shape')][string]$Action,
    [string]$Out = 'candidate-windows-x64',
    [string]$Dumps = 'candidate-dumps'
)
$ErrorActionPreference = 'Stop'
$Every = 5
$Run = Join-Path $Out 'commit-sampler.run'
$Samples = Join-Path $Out 'commit-samples.log'

function Write-Output-Var([string]$Line) {
    if ($env:GITHUB_OUTPUT) { Add-Content -Path $env:GITHUB_OUTPUT -Value $Line }
}

function Get-ErrorModeType {
    if (-not ('CrashWatch.ErrorMode' -as [type])) {
        Add-Type -Namespace CrashWatch -Name ErrorMode -MemberDefinition @'
[System.Runtime.InteropServices.DllImport("kernel32.dll")] public static extern uint GetErrorMode();
[System.Runtime.InteropServices.DllImport("kernel32.dll")] public static extern uint SetErrorMode(uint mode);
'@
    }
    [CrashWatch.ErrorMode]
}

function Format-ErrorMode([uint32]$m) {
    $names = @()
    if ($m -band 0x1) { $names += 'FAILCRITICALERRORS' }
    if ($m -band 0x2) { $names += 'NOGPFAULTERRORBOX (no WER on a crash)' }
    if ($m -band 0x4) { $names += 'NOALIGNMENTFAULTEXCEPT' }
    if ($m -band 0x8000) { $names += 'NOOPENFILEERRORBOX' }
    '0x{0:x} [{1}]' -f $m, ($names -join ', ')
}

# The crashing stack's frame count and depth, from cdb's `kn` block (its `# Child-SP` header to the first blank line):
# every numbered line is a frame, inline ones included, and the depth is the outermost Child-SP shown minus the
# innermost (the stack grows down), so it leaves out the outermost frame's own size.
function Get-StackShape([string[]]$Lines) {
    $start = -1
    for ($i = 0; $i -lt $Lines.Count; $i++) { if ($Lines[$i] -match '^\s*#\s+Child-SP') { $start = $i; break } }
    if ($start -lt 0) { return 'unknown (no kn block)' }
    $frames = 0
    $sps = @()
    for ($i = $start + 1; $i -lt $Lines.Count -and $Lines[$i].Trim() -ne ''; $i++) {
        $m = [regex]::Match($Lines[$i], '^([0-9a-f]+) (\S+)')
        if (-not $m.Success) { continue }
        $frames++
        $sp = $m.Groups[2].Value -replace '`', ''
        if ($sp -match '^[0-9a-f]{8,16}$') { $sps += [Convert]::ToUInt64($sp, 16) }
    }
    if ($sps.Count -lt 2) { return "$frames frames, depth unknown" }
    $lo = ($sps | Measure-Object -Minimum).Minimum
    $hi = ($sps | Measure-Object -Maximum).Maximum
    '{0} frames, {1:N0} bytes deep' -f $frames, ([uint64]$hi - [uint64]$lo)
}

# Keep both ends of the first kn walk. A truncated walk can end in another unwind fault (48934001755).
# On Windows x64 a dispatcher's Child-SP points to its CONTEXT, followed at +0x4f0 by its EXCEPTION_RECORD.
function Get-DispatcherSps([string[]]$Lines) {
    $walking = $false
    $first = $last = ''
    foreach ($line in $Lines) {
        if (-not $walking) { $walking = $line -match '^\s*#\s+Child-SP'; continue }
        if (-not $line.Trim()) { break }
        if ($line -match '^\s*[0-9a-f]+\s+([0-9a-f]{8}`?[0-9a-f]{8})\s+\S+\s+ntdll!KiUserExceptionDispatcher\b') {
            $last = '0x' + ($Matches[1] -replace '`', '')
            if (-not $first) { $first = $last }
        }
    }
    if ($last) { $last }
    if ($first -and $first -ne $last) { $first }
}

function Get-FaultCommands([string[]]$Lines) {
    $frames = @(Get-DispatcherSps $Lines)
    if (!$frames.Count -and !($Lines -match '\b(?:0x)?c0000005\b')) { return }
    # The dump exception is the original on a plain AV. Always include it, even if the stack walk failed.
    $stack = '.fnent @rip; !address @rip; .kframes 0x100; kn; dps @rsp-0x40 L0x1000'
    $cmd = ".echo Dump exception; .exr -1; .ecxr; $stack"
    foreach ($sp in $frames) {
        $exr = '0x{0:x}' -f ([Convert]::ToUInt64($sp.Substring(2), 16) + 0x4f0)
        # .exr prints ExceptionAddress. The outermost visible dispatcher need not be the original fault.
        $cmd += "; .echo Dispatcher CONTEXT $sp; .exr $exr; .cxr $sp; $stack"
    }
    "$cmd; ~*kn 0x30; lm; q" -split ';\s*'
}

function Write-Key([string]$Path) {
    if (Test-Path $Path) {
        $p = Get-ItemProperty -Path $Path
        $vals = $p.PSObject.Properties | Where-Object { $_.Name -notlike 'PS*' } | ForEach-Object { "$($_.Name)=$($_.Value)" }
        Write-Host "crash-watch: $Path : $($vals -join '; ')"
    } else {
        Write-Host "crash-watch: $Path : (absent)"
    }
}

function Get-Sample {
    $m = Get-CimInstance Win32_PerfFormattedData_PerfOS_Memory
    $mb = 1MB
    $top = Get-Process | Sort-Object PagedMemorySize64 -Descending | Select-Object -First 4 | ForEach-Object {
        # PagedMemorySize64 is the process's commit (PagefileUsage); the Peak one its peak so far. A process's peak
        # here is as of its last sample, up to $Every s before it exits, not at its exit.
        '{0}({1}) {2:N0}/{3:N0} MB' -f $_.ProcessName, $_.Id, ($_.PagedMemorySize64 / $mb), ($_.PeakPagedMemorySize64 / $mb)
    }
    '{0} committed {1:N0} MB of limit {2:N0} MB ({3:N1}%); top commit/peak: {4}' -f (Get-Date).ToUniversalTime().ToString('HH:mm:ss'),
        ($m.CommittedBytes / $mb), ($m.CommitLimit / $mb), (100.0 * $m.CommittedBytes / $m.CommitLimit), ($top -join ', ')
}

switch ($Action) {
    'start' {
        New-Item -ItemType Directory -Force -Path $Out, $Dumps | Out-Null
        $dumpDir = (Resolve-Path $Dumps).Path
        # Full dumps stay separate from the candidate's uploadable minidumps, even when cdb is absent.
        if ($env:GITHUB_ENV) {
            $full = New-Item -ItemType Directory -Force -Path "$dumpDir-full"
            Add-Content -Path $env:GITHUB_ENV -Value "PE_APP_FULL_DUMPS=$($full.FullName)"
        }
        # The sampler gets absolute paths: it doesn't depend on the folder it starts in.
        $Out = (Resolve-Path $Out).Path
        $Run = Join-Path $Out 'commit-sampler.run'
        $Samples = Join-Path $Out 'commit-samples.log'
        $wer = 'HKLM:\SOFTWARE\Microsoft\Windows\Windows Error Reporting'
        $key = Join-Path $wer 'LocalDumps'
        # The global default. ci_crash_run.ps1 adds exact test image names once cargo knows their hashes.
        New-Item -Path $key -Force | Out-Null
        New-ItemProperty -Path $key -Name DumpFolder -PropertyType ExpandString -Value $dumpDir -Force | Out-Null
        New-ItemProperty -Path $key -Name DumpType -PropertyType DWord -Value 1 -Force | Out-Null   # a minidump
        New-ItemProperty -Path $key -Name DumpCount -PropertyType DWord -Value 10 -Force | Out-Null
        New-ItemProperty -Path $wer -Name DontShowUI -PropertyType DWord -Value 1 -Force | Out-Null
        $disabled = (Get-ItemProperty -Path $wer -Name Disabled -ErrorAction SilentlyContinue).Disabled
        $svc = Get-Service WerSvc -ErrorAction SilentlyContinue
        if ($svc -and $svc.StartType -eq 'Disabled') { Set-Service WerSvc -StartupType Manual }
        Start-Service WerSvc -ErrorAction SilentlyContinue
        $svc = Get-Service WerSvc -ErrorAction SilentlyContinue
        Write-Host "crash-watch: WER LocalDumps -> $dumpDir (minidump, at most 10); WER Disabled=$disabled, WerSvc $($svc.Status)/$($svc.StartType)"
        Write-Host "crash-watch: this step's error mode $(Format-ErrorMode ((Get-ErrorModeType)::GetErrorMode()))"
        Write-Key $key
        Write-Key 'HKLM:\SOFTWARE\Policies\Microsoft\Windows\Windows Error Reporting'
        Write-Key 'HKLM:\SOFTWARE\Microsoft\Windows NT\CurrentVersion\AeDebug'
        Set-Content -Path $Run -Value $PID
        $p = Start-Process -FilePath pwsh -ArgumentList @('-NoProfile', '-NonInteractive', '-File', $PSCommandPath, 'sample', '-Out', $Out) -WindowStyle Hidden -PassThru
        Set-Content -Path (Join-Path $Out 'commit-sampler.pid') -Value $p.Id
        Write-Host "crash-watch: commit sampler pid $($p.Id), every $Every s -> $Samples"
        Write-Host ('crash-watch: ' + (Get-Sample))
    }
    'shape' {
        # A saved cdb text's frames and depth, as analyze prints them (for checking the parsing).
        $lines = Get-Content $Dumps
        Write-Host "crash-watch: $Dumps : $(Get-StackShape $lines); dispatcher contexts: $(Get-DispatcherSps $lines)"
    }
    'errmode' {
        Write-Host "crash-watch: error mode $(Format-ErrorMode ((Get-ErrorModeType)::GetErrorMode()))"
    }
    'sample' {
        while (Test-Path $Run) {
            try { Add-Content -Path $Samples -Value (Get-Sample) } catch { Add-Content -Path $Samples -Value "sample failed: $_" }
            Start-Sleep -Seconds $Every
        }
    }
    'stop' {
        Remove-Item -Path $Run -Force -ErrorAction SilentlyContinue
        $pidFile = Join-Path $Out 'commit-sampler.pid'
        if (Test-Path $pidFile) {
            Stop-Process -Id ([int](Get-Content $pidFile)) -Force -ErrorAction SilentlyContinue
        }
        if (Test-Path $Samples) {
            $peak = Get-Content $Samples | Where-Object { $_ -match '\((\d+(\.\d+)?)%\)' } |
                Sort-Object { [double]([regex]::Match($_, '\((\d+(\.\d+)?)%\)').Groups[1].Value) } -Descending | Select-Object -First 1
            $n = (Get-Content $Samples).Count
            Write-Host "crash-watch: $n commit samples; the highest: $peak"
        } else {
            Write-Host 'crash-watch: no commit samples'
        }
    }
    'analyze' {
        $found = @(Get-ChildItem -Path $Dumps -Filter *.dmp -ErrorAction SilentlyContinue)
        $hasMini = $found.Count -gt 0
        # Full dumps: one folder per image (ci_crash_run.ps1).
        $found += @(Get-ChildItem -Path "$Dumps-full" -Filter *.dmp -Recurse -ErrorAction SilentlyContinue)
        $cdb = @(
            "${env:ProgramFiles(x86)}\Windows Kits\10\Debuggers\x64\cdb.exe",
            "$env:ProgramFiles\Windows Kits\10\Debuggers\x64\cdb.exe"
        ) | Where-Object { Test-Path $_ } | Select-Object -First 1
        if (-not $cdb) { $cdb = (Get-Command cdb.exe -ErrorAction SilentlyContinue).Source }
        Write-Host "crash-watch: cdb: $(if ($cdb) { $cdb } else { 'none on this image' })"
        # Whether WER saw a crash at all: its report folders.
        foreach ($f in 'ReportArchive', 'ReportQueue') {
            $dir = Join-Path $env:ProgramData "Microsoft\Windows\WER\$f"
            $items = @(Get-ChildItem -Path $dir -ErrorAction SilentlyContinue | Sort-Object LastWriteTime -Descending | Select-Object -First 8)
            Write-Host "crash-watch: WER $f : $(if ($items.Count) { ($items | ForEach-Object { $_.Name }) -join ', ' } else { '(empty)' })"
        }
        if ($found.Count -eq 0) {
            Write-Host 'crash-watch: no crash dump: no process died on an unhandled exception (or WER wrote none)'
            return
        }
        if (-not $cdb) {
            Write-Host "crash-watch: $($found.Count) dump(s) but no cdb on this image: $($found.Name -join ', ')"
            if ($hasMini) { Write-Output-Var 'missing=true' }
            return
        }
        # Release test binaries, and tier 1's debug ones (they stay until candidate_checks.sh frees the debug build).
        $syms = (Join-Path (Get-Location) 'target\release\deps') + ';' + (Join-Path (Get-Location) 'target\debug\deps')
        foreach ($d in $found) {
            $text = Join-Path $Out ("cdb-" + $d.BaseName + '.txt')
            # The crashing thread: its context and all its frames (cdb's numbers are hex: 0x10000 frames), then the
            # analysis. A minidump has no TEB type without ntdll's symbols, so the depth comes from the frames.
            & $cdb -z $d.FullName -y $syms -c '.ecxr; r rsp; .kframes 0x10000; kn; .exr -1; !analyze -v; q' *> $text
            $all = Get-Content $text
            $shape = Get-StackShape $all
            Write-Host "crash-watch: $($d.Name): the crashing thread's stack is $shape"
            # The whole text: !analyze's FAULTING_THREAD part comes after a deep stack's frames.
            $all | ForEach-Object { Write-Host $_ }
            Write-Host "::error title=windows-x64 crash dump::$($d.Name): $shape; the stack is in $text (the log artifact)"
            $commands = Get-FaultCommands $all
            if ($commands) {
                $ftext = Join-Path $Out ("cdb-" + $d.BaseName + '-first-fault.txt')
                $cmdFile = [IO.Path]::GetTempFileName()
                try {
                    Set-Content -LiteralPath $cmdFile -Value $commands -Encoding ascii
                    & $cdb -z $d.FullName -y $syms -cf $cmdFile *> $ftext
                } finally {
                    Remove-Item -LiteralPath $cmdFile -Force
                }
                Write-Host "crash-watch: $($d.Name): exception records and stacks in $ftext"
                # The log leaves out stack words that name no symbol or lie past the stack's end (????); the artifact has all.
                Get-Content $ftext | Where-Object { $_ -notmatch '^[0-9a-f]{8}`[0-9a-f]{8}\s+[0-9a-f?]{8}`[0-9a-f?]{8}\s*$' } |
                    ForEach-Object { Write-Host $_ }
            }
        }
    }
    'scan' {
        $patterns = 'ghs_[A-Za-z0-9]{20,}', 'ghp_[A-Za-z0-9]{20,}', 'gho_[A-Za-z0-9]{20,}', 'github_pat_[A-Za-z0-9_]{20,}', 'ACTIONS_[A-Z_]*TOKEN'
        $hits = 0
        foreach ($d in @(Get-ChildItem -Path $Dumps -Filter *.dmp -ErrorAction SilentlyContinue)) {
            $bytes = [IO.File]::ReadAllBytes($d.FullName)
            # Both encodings: an environment block is UTF-16.
            foreach ($text in [Text.Encoding]::GetEncoding(28591).GetString($bytes), [Text.Encoding]::Unicode.GetString($bytes),
                [Text.Encoding]::Unicode.GetString($bytes, 1, $bytes.Length - 1)) {
                foreach ($p in $patterns) {
                    if ([regex]::IsMatch($text, $p)) { Write-Host "crash-watch: $($d.Name) holds a string like /$p/: not uploading"; $hits++ }
                }
            }
        }
        if ($hits -eq 0) { Write-Output-Var 'clean=true'; Write-Host 'crash-watch: no token-shaped string in the dumps' }
        else { exit 1 }
    }
}
