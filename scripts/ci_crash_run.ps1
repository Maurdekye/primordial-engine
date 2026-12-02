# Runs a program with WER's crash handling allowed (scripts/ci_crash_watch.ps1): it clears SEM_NOGPFAULTERRORBOX
# (0x2) from this process's error mode, which the program and its children inherit, so a crash among them reaches
# WER and its LocalDumps dump. Every argument after the program goes to it as it is; the exit code is the program's.
#
#   pwsh -NoProfile -File scripts/ci_crash_run.ps1 <program> <args...>
#
# PE_CRASH_RUN_VERBOSE=1 prints the error mode before and after.
if ($args.Count -eq 0) { Write-Error 'ci_crash_run.ps1: no program'; exit 2 }
if (-not ('CrashRun.ErrorMode' -as [type])) {
    Add-Type -Namespace CrashRun -Name ErrorMode -MemberDefinition @'
[System.Runtime.InteropServices.DllImport("kernel32.dll")] public static extern uint GetErrorMode();
[System.Runtime.InteropServices.DllImport("kernel32.dll")] public static extern uint SetErrorMode(uint mode);
'@
}
$before = [CrashRun.ErrorMode]::GetErrorMode()
[void][CrashRun.ErrorMode]::SetErrorMode($before -band (-bnot [uint32]2))
if ($env:PE_CRASH_RUN_VERBOSE) {
    Write-Host ('crash-run: {0}: error mode 0x{1:x} -> 0x{2:x}' -f $args[0], $before, [CrashRun.ErrorMode]::GetErrorMode())
}
$program = $args[0]
$rest = @($args | Select-Object -Skip 1)
& $program @rest
exit $LASTEXITCODE
