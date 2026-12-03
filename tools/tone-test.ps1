# Real capture test: two processes play different tones; record each one alone
# and check the recording holds only its own tone. Run from an interactive
# console session (a disconnected/RDP-less session has no audio endpoints).
#   pwsh -NoProfile -File tools/tone-test.ps1
param([string] $Exe = "$PSScriptRoot\..\target\release\app_audio_recorder.exe", [int] $Seconds = 6)
$ErrorActionPreference = 'Stop'
$tmp = Join-Path $env:TEMP "aar-tone-test"; New-Item -ItemType Directory -Force $tmp | Out-Null

function New-Tone([string] $Path, [double] $Hz) {
    $rate = 44100; $n = $rate * 2
    $ms = New-Object IO.MemoryStream; $w = New-Object IO.BinaryWriter($ms)
    $w.Write([Text.Encoding]::ASCII.GetBytes('RIFF')); $w.Write([int](36 + $n * 2))
    $w.Write([Text.Encoding]::ASCII.GetBytes('WAVEfmt ')); $w.Write([int]16); $w.Write([int16]1); $w.Write([int16]1)
    $w.Write([int]$rate); $w.Write([int]($rate * 2)); $w.Write([int16]2); $w.Write([int16]16)
    $w.Write([Text.Encoding]::ASCII.GetBytes('data')); $w.Write([int]($n * 2))
    for ($i = 0; $i -lt $n; $i++) { $w.Write([int16](8000 * [math]::Sin(2 * [math]::PI * $Hz * $i / $rate))) }
    [IO.File]::WriteAllBytes($Path, $ms.ToArray())
}

# Estimates a pure tone's frequency from zero crossings of the left channel.
function Measure-Wav([string] $Path) {
    $b = [IO.File]::ReadAllBytes($Path)
    $i = 12; while ([Text.Encoding]::ASCII.GetString($b, $i, 4) -ne 'data') { $i += 8 + [BitConverter]::ToInt32($b, $i + 4) }
    $ch = [BitConverter]::ToInt16($b, 22); $rate = [BitConverter]::ToInt32($b, 24); $start = $i + 8
    $frames = [int](([BitConverter]::ToInt32($b, $i + 4)) / (2 * $ch))
    $cross = 0; $prev = 0; $sum = 0.0
    for ($f = 0; $f -lt $frames; $f++) {
        $s = [BitConverter]::ToInt16($b, $start + $f * 2 * $ch); $sum += [double]$s * $s
        if (($prev -lt 0 -and $s -ge 0)) { $cross++ }; $prev = $s
    }
    $dur = $frames / $rate
    [pscustomobject]@{ File = (Split-Path $Path -Leaf); Seconds = [math]::Round($dur, 2)
        Hz = [math]::Round($cross / [math]::Max($dur, 0.001)); Rms = [math]::Round([math]::Sqrt($sum / [math]::Max($frames, 1))) }
}

$a = "$tmp\a440.wav"; $b = "$tmp\b1000.wav"; New-Tone $a 440; New-Tone $b 1000
$play = { param($f) "(New-Object Media.SoundPlayer '$f').PlayLooping(); Start-Sleep 60" }
$pa = Start-Process powershell -PassThru -WindowStyle Hidden -ArgumentList '-NoProfile', '-Command', (& $play $a)
$pb = Start-Process powershell -PassThru -WindowStyle Hidden -ArgumentList '-NoProfile', '-Command', (& $play $b)
Start-Sleep 2
try {
    & $Exe --record-pid $pa.Id --seconds $Seconds --out "$tmp\rec-a.wav" | Out-Null
    & $Exe --record-pid $pb.Id --seconds $Seconds --out "$tmp\rec-b.wav" | Out-Null
    & $Exe --record-pid $pa.Id --seconds $Seconds --out "$tmp\rec-a.mp3" | Out-Null
} finally { Stop-Process -Id $pa.Id, $pb.Id -ErrorAction SilentlyContinue }

$r = @(Measure-Wav "$tmp\rec-a.wav"; Measure-Wav "$tmp\rec-b.wav")
$r | Format-Table
$ok = ($r[0].Hz -in 400..480) -and ($r[1].Hz -in 950..1050) -and ($r[0].Rms -gt 100) -and ($r[1].Rms -gt 100)
Write-Host ("MP3 written: " + (Test-Path "$tmp\rec-a.mp3"))
Write-Host ($ok ? 'PASS: each recording holds only its own tone (expect ~440 and ~1000 Hz)' : 'FAIL: see table (Hz near 0 or mixed = wrong capture)') -ForegroundColor ($ok ? 'Green' : 'Red')
