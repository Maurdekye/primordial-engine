# Runs a program with WER's crash handling allowed (scripts/ci_crash_watch.ps1): it clears SEM_NOGPFAULTERRORBOX
# (0x2) from this process's error mode, which the program and its children inherit, so a crash among them reaches
# WER and its LocalDumps dump. Every argument after the program goes to it as it is; the exit code is the program's.
#
#   pwsh -NoProfile -File scripts/ci_crash_run.ps1 <program> <args...>
#
# PE_CRASH_RUN_VERBOSE=1 prints the error mode before and after.
#
# The arguments come from the process's own command line, not from $args: `pwsh -File` takes one that starts with a dash
# and holds a colon for a parameter with its value and cuts it there. `--skip=sim::tests::x` came as `--skip=sim` and
# `:tests::x`, which names no test, so every test program of a Windows job ran nothing and passed (2026-12-25, run
# 51806482536). scripts/test_ci_crash_run.sh tests it.
$all = @([Environment]::GetCommandLineArgs())
$file = 1; while ($file -lt $all.Count -and $all[$file] -notin '-File', '-f') { $file++ }
if ($file + 1 -ge $all.Count) { Write-Error 'ci_crash_run.ps1: run it with pwsh -File'; exit 2 }
$argv = @($all | Select-Object -Skip ($file + 2))
if ($argv.Count -eq 0) { Write-Error 'ci_crash_run.ps1: no program'; exit 2 }
if (-not ('CrashRun.ErrorMode' -as [type])) {
    Add-Type -Namespace CrashRun -Name ErrorMode -MemberDefinition @'
[System.Runtime.InteropServices.DllImport("kernel32.dll")] public static extern uint GetErrorMode();
[System.Runtime.InteropServices.DllImport("kernel32.dll")] public static extern uint SetErrorMode(uint mode);
'@
}
$before = [CrashRun.ErrorMode]::GetErrorMode()
[void][CrashRun.ErrorMode]::SetErrorMode($before -band (-bnot [uint32]2))
if ($env:PE_CRASH_RUN_VERBOSE) {
    Write-Host ('crash-run: {0}: error mode 0x{1:x} -> 0x{2:x}' -f $argv[0], $before, [CrashRun.ErrorMode]::GetErrorMode())
}
$program = $argv[0]
$rest = @($argv | Select-Object -Skip 1)
# WER takes an exact image name. Build the same test targets without running them first, so even
# the first launch of a new pe_app-<hash>.exe gets a full dump. Never change WER on local runs.
if ($env:GITHUB_ACTIONS -eq 'true' -and $env:PE_APP_FULL_DUMPS -and $program -eq 'cargo' -and
    $rest[0] -eq 'test' -and $rest -notcontains '--doc' -and ($rest -contains 'pe-app' -or $rest -contains '--workspace')) {
    $build = foreach ($arg in $rest) { if ($arg -eq '--') { break }; $arg }
    & $program @build --no-run
    if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
    $profile = if ($build -contains '--release') { 'release' } else { 'debug' }
    $root = if ($env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR } else { 'target' }
    $wer = 'HKLM:\SOFTWARE\Microsoft\Windows\Windows Error Reporting\LocalDumps'
    $names = @('pe-app.exe')
    $names += Get-ChildItem -Path "$root\$profile\deps" -Filter 'pe_app-*.exe' -File -ErrorAction Stop |
        Where-Object { $_.Name -match '^pe_app-[0-9a-f]+\.exe$' } | ForEach-Object { $_.Name }
    foreach ($name in $names) {
        $key = Join-Path $wer $name
        # WER's DumpCount counts the files in the dump folder, whatever program wrote them: one folder per image.
        $folder = New-Item -ItemType Directory -Force -Path (Join-Path $env:PE_APP_FULL_DUMPS $name) -ErrorAction Stop
        New-Item -Path $key -Force -ErrorAction Stop | Out-Null
        New-ItemProperty -Path $key -Name DumpFolder -PropertyType ExpandString -Value $folder.FullName -Force -ErrorAction Stop | Out-Null
        New-ItemProperty -Path $key -Name DumpType -PropertyType DWord -Value 2 -Force -ErrorAction Stop | Out-Null
        New-ItemProperty -Path $key -Name DumpCount -PropertyType DWord -Value 2 -Force -ErrorAction Stop | Out-Null
        Write-Host "crash-run: full dumps for $name (at most two)"
    }
}
& $program @rest
exit $LASTEXITCODE
