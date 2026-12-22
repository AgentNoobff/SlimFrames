<#
.SYNOPSIS
    Deep diagnostic script for SlimFrames recording stutter and frame-pacing issues.

.DESCRIPTION
    Collects full hardware, AMD/DXGI/driver, display, Windows graphics flags,
    competing processes, timer resolution, SlimFrames settings, live GPU/CPU/disk
    counters, pure-C# MP4 frame-timing analysis, direct AMD AMF encode benchmarks,
    direct DXGI Desktop Duplication pacing probes, and a controlled slimframes.exe
    --selftest A/B isolation matrix.

    Zero external dependencies required. Works on Windows PowerShell 5.1 and 7+.
    Read-only with respect to system settings and SlimFrames configuration.

.EXAMPLE
    powershell -ExecutionPolicy Bypass -File .\diagnose-stutter.ps1

.EXAMPLE
    powershell -ExecutionPolicy Bypass -File .\diagnose-stutter.ps1 -ExePath "C:\path\to\slimframes.exe" -TestSeconds 10

.EXAMPLE
    powershell -ExecutionPolicy Bypass -File .\diagnose-stutter.ps1 -Mp4Path "C:\Users\me\Videos\clip.mp4" -SkipSelftest
#>

[CmdletBinding()]
param(
    [string]$ExePath = "",
    [string[]]$Mp4Path = @(),
    [string]$OutputDir = "",
    [int]$TestSeconds = 8,
    [int]$DupSeconds = 6,
    [string]$WindowTitle = "",
    [switch]$SkipSelftest,
    [switch]$SkipBenchmarks,
    [switch]$SkipDuplication,
    [switch]$SkipCrashTest,
    [switch]$IncludeHevc,
    [switch]$KeepVideos,
    [switch]$Redact,
    [switch]$NoPause
)

Set-StrictMode -Version Latest
$ErrorActionPreference = "Continue"

# ------------------------------------------------------------------------------
# Setup output folder and logging
# ------------------------------------------------------------------------------

$timestamp = Get-Date -Format "yyyyMMdd-HHmmss"
if ([string]::IsNullOrWhiteSpace($OutputDir)) {
    $OutputDir = Join-Path (Get-Location).Path "SlimFrames-Diag-$timestamp"
}
$csvDir = Join-Path $OutputDir "frame-csv"
$videoDir = Join-Path $OutputDir "videos"
New-Item -ItemType Directory -Path $OutputDir -Force | Out-Null
New-Item -ItemType Directory -Path $csvDir -Force | Out-Null
New-Item -ItemType Directory -Path $videoDir -Force | Out-Null

$reportPath = Join-Path $OutputDir "report.txt"
$jsonPath = Join-Path $OutputDir "report.json"

$script:LogLines = New-Object System.Collections.Generic.List[string]
$script:Findings = New-Object System.Collections.Generic.List[psobject]
$script:ReportData = [ordered]@{
    generated_at = (Get-Date).ToString("o")
    script_version = "1.0.0"
    system = [ordered]@{}
    displays = @()
    gpus = @()
    graphics_flags = [ordered]@{}
    power = [ordered]@{}
    storage = @()
    processes = [ordered]@{}
    services = @()
    driver_files = @()
    configs = @()
    hook_cache = @()
    timer = $null
    dxgi_adapters = @()
    amf_probe = $null
    duplication_probe = $null
    existing_mp4s = @()
    selftest_matrix = @()
    crash_forensics = [ordered]@{}
    teardown_tests = @()
    findings = @()
}

function Sanitize-Text([string]$text) {
    if ($null -eq $text) { return "" }
    if ($Redact -and -not [string]::IsNullOrEmpty($env:USERNAME)) {
        $escaped = [regex]::Escape($env:USERNAME)
        $text = [regex]::Replace($text, $escaped, "<USER>", [System.Text.RegularExpressions.RegexOptions]::IgnoreCase)
    }
    return $text
}

function Write-Log([string]$text = "", [string]$color = "Gray") {
    $clean = Sanitize-Text $text
    $script:LogLines.Add($clean)
    try {
        [System.IO.File]::AppendAllText($reportPath, $clean + [Environment]::NewLine, [System.Text.Encoding]::UTF8)
    } catch {}
    if ($color -eq "Gray") {
        Write-Host $clean
    } else {
        Write-Host $clean -ForegroundColor $color
    }
}

function Write-Section([string]$title) {
    Write-Log ""
    Write-Log ("=" * 88) "Cyan"
    Write-Log "  $title" "Cyan"
    Write-Log ("=" * 88) "Cyan"
}

function Add-Finding([string]$severity, [string]$area, [string]$message, [string]$evidence = "") {
    $obj = [pscustomobject]@{
        severity = $severity
        area = $area
        message = (Sanitize-Text $message)
        evidence = (Sanitize-Text $evidence)
    }
    $script:Findings.Add($obj)
    $color = switch ($severity) {
        "CRITICAL" { "Red" }
        "WARN"     { "Yellow" }
        "OK"       { "Green" }
        default    { "Gray" }
    }
    $suffix = if ($evidence) { " | $evidence" } else { "" }
    Write-Log "  [$severity][$area] $message$suffix" $color
}

function Save-Report {
    $script:ReportData.findings = @($script:Findings)
    [System.IO.File]::WriteAllLines($reportPath, $script:LogLines, [System.Text.Encoding]::UTF8)
    try {
        $json = $script:ReportData | ConvertTo-Json -Depth 10
        [System.IO.File]::WriteAllText($jsonPath, $json, [System.Text.Encoding]::UTF8)
    } catch {
        Write-Log "  [WARN] Failed to write report.json ($($_.Exception.Message))" "Yellow"
    }
}

function Try-GetRegistryValue([string]$path, [string]$name) {
    try {
        $item = Get-ItemProperty -Path $path -Name $name -ErrorAction Stop
        return $item.$name
    } catch {
        return $null
    }
}

function Get-FileVersionInfoSafe([string]$path) {
    if (-not (Test-Path $path)) { return $null }
    try {
        $fi = Get-Item $path -ErrorAction Stop
        $vi = $fi.VersionInfo
        $sig = $null
        try {
            $s = Get-AuthenticodeSignature $path -ErrorAction Stop
            $sig = "$($s.Status) ($($s.SignerCertificate.Subject))"
        } catch {
            $sig = "unknown"
        }
        return [pscustomobject]@{
            path = $path
            size_bytes = $fi.Length
            last_write = $fi.LastWriteTime.ToString("yyyy-MM-dd HH:mm:ss")
            file_version = $vi.FileVersion
            product_version = $vi.ProductVersion
            company = $vi.CompanyName
            description = $vi.FileDescription
            signature = $sig
        }
    } catch {
        return $null
    }
}

Write-Log "SlimFrames Deep Stutter Diagnostic v1.0.0" "White"
Write-Log "Started at $(Get-Date -Format 'yyyy-MM-dd HH:mm:ss')  |  PS $($PSVersionTable.PSVersion)  |  Output: $OutputDir" "White"
Write-Log "This script does NOT modify Windows settings, drivers, or your settings.json." "DarkGray"

# ------------------------------------------------------------------------------
# Compile pure-C# 5 diagnostic helper library (zero external dependencies)
# ------------------------------------------------------------------------------

$csharpSource = @'
using System;
using System.Collections.Generic;
using System.Diagnostics;
using System.IO;
using System.Runtime.InteropServices;
using System.Text;
using System.Threading;

namespace SlimFramesDiag
{
    // -------------------------------------------------------------------------
    // Timer Resolution & Sleep Overshoot Probe
    // -------------------------------------------------------------------------
    public class SleepStats
    {
        public int TargetMs { get; set; }
        public int Samples { get; set; }
        public double MinMs { get; set; }
        public double AvgMs { get; set; }
        public double P50Ms { get; set; }
        public double P95Ms { get; set; }
        public double MaxMs { get; set; }
    }

    public class TimerReport
    {
        public double MinResMs { get; set; }
        public double MaxResMs { get; set; }
        public double CurrentResBeforeMs { get; set; }
        public double CurrentResDuringMs { get; set; }
        public bool BeginPeriodOk { get; set; }
        public SleepStats Sleep1Before { get; set; }
        public SleepStats Sleep1During { get; set; }
        public SleepStats Sleep16During { get; set; }
    }

    public static class TimerProbe
    {
        [DllImport("ntdll.dll")]
        private static extern int NtQueryTimerResolution(out uint minRes, out uint maxRes, out uint curRes);

        [DllImport("winmm.dll")]
        private static extern uint timeBeginPeriod(uint uPeriod);

        [DllImport("winmm.dll")]
        private static extern uint timeEndPeriod(uint uPeriod);

        private static SleepStats MeasureSleep(int ms, int count)
        {
            double[] vals = new double[count];
            Stopwatch sw = new Stopwatch();
            for (int i = 0; i < count; i++)
            {
                sw.Restart();
                Thread.Sleep(ms);
                sw.Stop();
                vals[i] = sw.Elapsed.TotalMilliseconds;
            }
            Array.Sort(vals);
            double sum = 0;
            for (int i = 0; i < count; i++) sum += vals[i];
            SleepStats s = new SleepStats();
            s.TargetMs = ms;
            s.Samples = count;
            s.MinMs = vals[0];
            s.AvgMs = sum / count;
            s.P50Ms = vals[(int)((count - 1) * 0.50)];
            s.P95Ms = vals[(int)((count - 1) * 0.95)];
            s.MaxMs = vals[count - 1];
            return s;
        }

        public static TimerReport Run()
        {
            TimerReport r = new TimerReport();
            uint minR = 0, maxR = 0, curR = 0;
            if (NtQueryTimerResolution(out minR, out maxR, out curR) == 0)
            {
                r.MinResMs = minR / 10000.0;
                r.MaxResMs = maxR / 10000.0;
                r.CurrentResBeforeMs = curR / 10000.0;
            }
            r.Sleep1Before = MeasureSleep(1, 30);
            uint br = timeBeginPeriod(1);
            r.BeginPeriodOk = (br == 0);
            try
            {
                uint c2 = 0;
                if (NtQueryTimerResolution(out minR, out maxR, out c2) == 0)
                {
                    r.CurrentResDuringMs = c2 / 10000.0;
                }
                r.Sleep1During = MeasureSleep(1, 80);
                r.Sleep16During = MeasureSleep(16, 40);
            }
            finally
            {
                if (r.BeginPeriodOk) timeEndPeriod(1);
            }
            return r;
        }
    }

    // -------------------------------------------------------------------------
    // MP4 / ISO BMFF Deep Frame-Timing Analyzer
    // -------------------------------------------------------------------------
    public class FrameSpike
    {
        public int Index { get; set; }
        public double TimeSec { get; set; }
        public double DeltaMs { get; set; }
        public double RatioToMedian { get; set; }
        public uint SizeBytes { get; set; }
        public bool IsKey { get; set; }
    }

    public class Mp4Report
    {
        public string Path { get; set; }
        public long FileSizeBytes { get; set; }
        public string Error { get; set; }
        public bool Fragmented { get; set; }
        public bool HasMoov { get; set; }
        public string VideoCodec { get; set; }
        public uint Width { get; set; }
        public uint Height { get; set; }
        public uint VideoTimescale { get; set; }
        public double VideoDurationSec { get; set; }
        public double AudioDurationSec { get; set; }
        public int AudioTrackCount { get; set; }
        public double AvDriftMs { get; set; }
        public int TotalFrames { get; set; }
        public int KeyframeCount { get; set; }
        public bool HasCtts { get; set; }
        public int NonZeroCttsCount { get; set; }
        public double AvgFps { get; set; }
        public double NominalFps { get; set; }
        public double VideoBitrateMbps { get; set; }
        public double MinDeltaMs { get; set; }
        public double P1DeltaMs { get; set; }
        public double P5DeltaMs { get; set; }
        public double P25DeltaMs { get; set; }
        public double P50DeltaMs { get; set; }
        public double MeanDeltaMs { get; set; }
        public double P75DeltaMs { get; set; }
        public double P95DeltaMs { get; set; }
        public double P99DeltaMs { get; set; }
        public double P999DeltaMs { get; set; }
        public double MaxDeltaMs { get; set; }
        public double StdDevMs { get; set; }
        public double MeanAbsJitterMs { get; set; }
        public double OnePercentLowFps { get; set; }
        public double PointOnePercentLowFps { get; set; }
        public int TinyUnder1Ms { get; set; }
        public int MicroUnder5Ms { get; set; }
        public int DropsOver1_5x { get; set; }
        public int DropsOver2x { get; set; }
        public int DropsOver3x { get; set; }
        public int SpikesOnKeyframe { get; set; }
        public int SpikesNearKeyframe { get; set; }
        public string BeatPatternHint { get; set; }
        public double SmoothnessScore { get; set; }
        public int HistLt1 { get; set; }
        public int Hist1To8 { get; set; }
        public int Hist8To14 { get; set; }
        public int Hist14To18 { get; set; }
        public int Hist18To25 { get; set; }
        public int Hist25To35 { get; set; }
        public int Hist35To55 { get; set; }
        public int Hist55To100 { get; set; }
        public int Hist100To250 { get; set; }
        public int HistGt250 { get; set; }
        public double MinGopSec { get; set; }
        public double MaxGopSec { get; set; }
        public uint AvgKeyBytes { get; set; }
        public uint AvgDeltaBytes { get; set; }
        public uint MaxFrameBytes { get; set; }
        public double[] First20DeltasMs { get; set; }
        public FrameSpike[] Worst20Spikes { get; set; }
    }

    public static class Mp4Analyzer
    {
        private static uint ReadU32(byte[] b, int o)
        {
            return ((uint)b[o] << 24) | ((uint)b[o + 1] << 16) | ((uint)b[o + 2] << 8) | b[o + 3];
        }

        private static int ReadI32(byte[] b, int o)
        {
            return unchecked((int)ReadU32(b, o));
        }

        private static ulong ReadU64(byte[] b, int o)
        {
            return ((ulong)ReadU32(b, o) << 32) | ReadU32(b, o + 4);
        }

        private static ushort ReadU16(byte[] b, int o)
        {
            return (ushort)((b[o] << 8) | b[o + 1]);
        }

        private static string FourCc(byte[] b, int o)
        {
            return Encoding.ASCII.GetString(b, o, 4);
        }

        private class TrackInfo
        {
            public string Handler = "";
            public uint Timescale = 0;
            public ulong Duration = 0;
            public string Codec = "";
            public uint Width = 0;
            public uint Height = 0;
            public List<uint> SttsCounts = new List<uint>();
            public List<uint> SttsDeltas = new List<uint>();
            public HashSet<int> Keyframes = new HashSet<int>();
            public List<uint> Sizes = new List<uint>();
            public bool HasCtts = false;
            public int NonZeroCtts = 0;
        }

        private static void ParseBoxContainer(byte[] data, int start, int end, Action<string, int, int> onBox)
        {
            int pos = start;
            while (pos + 8 <= end)
            {
                ulong size = ReadU32(data, pos);
                string type = FourCc(data, pos + 4);
                int hdr = 8;
                if (size == 1)
                {
                    if (pos + 16 > end) break;
                    size = ReadU64(data, pos + 8);
                    hdr = 16;
                }
                else if (size == 0)
                {
                    size = (ulong)(end - pos);
                }
                if (size < (ulong)hdr) break;
                ulong next = (ulong)pos + size;
                if (next > (ulong)end) break;
                onBox(type, pos + hdr, (int)next);
                pos = (int)next;
            }
        }

        private static void ParseTrack(byte[] moov, int start, int end, TrackInfo t)
        {
            ParseBoxContainer(moov, start, end, delegate(string type, int s, int e)
            {
                if (type == "mdia" || type == "minf" || type == "stbl")
                {
                    ParseTrack(moov, s, e, t);
                }
                else if (type == "hdlr" && e - s >= 12)
                {
                    t.Handler = FourCc(moov, s + 8);
                }
                else if (type == "mdhd" && e - s >= 24)
                {
                    byte ver = moov[s];
                    if (ver == 1 && e - s >= 32)
                    {
                        t.Timescale = ReadU32(moov, s + 20);
                        t.Duration = ReadU64(moov, s + 24);
                    }
                    else
                    {
                        t.Timescale = ReadU32(moov, s + 12);
                        t.Duration = ReadU32(moov, s + 16);
                    }
                }
                else if (type == "stsd" && e - s >= 16)
                {
                    uint cnt = ReadU32(moov, s + 4);
                    if (cnt > 0 && s + 16 <= e)
                    {
                        uint esize = ReadU32(moov, s + 8);
                        t.Codec = FourCc(moov, s + 12);
                        if (t.Handler == "vide" && esize >= 40 && s + 8 + 40 <= e)
                        {
                            t.Width = ReadU16(moov, s + 8 + 32);
                            t.Height = ReadU16(moov, s + 8 + 34);
                        }
                    }
                }
                else if (type == "stts" && e - s >= 8)
                {
                    uint cnt = ReadU32(moov, s + 4);
                    int p = s + 8;
                    for (uint i = 0; i < cnt && p + 8 <= e; i++, p += 8)
                    {
                        t.SttsCounts.Add(ReadU32(moov, p));
                        t.SttsDeltas.Add(ReadU32(moov, p + 4));
                    }
                }
                else if (type == "stss" && e - s >= 8)
                {
                    uint cnt = ReadU32(moov, s + 4);
                    int p = s + 8;
                    for (uint i = 0; i < cnt && p + 4 <= e; i++, p += 4)
                    {
                        t.Keyframes.Add((int)ReadU32(moov, p) - 1);
                    }
                }
                else if (type == "stsz" && e - s >= 12)
                {
                    uint uniform = ReadU32(moov, s + 4);
                    uint cnt = ReadU32(moov, s + 8);
                    if (uniform > 0)
                    {
                        for (uint i = 0; i < cnt; i++) t.Sizes.Add(uniform);
                    }
                    else
                    {
                        int p = s + 12;
                        for (uint i = 0; i < cnt && p + 4 <= e; i++, p += 4)
                        {
                            t.Sizes.Add(ReadU32(moov, p));
                        }
                    }
                }
                else if (type == "ctts" && e - s >= 8)
                {
                    t.HasCtts = true;
                    uint cnt = ReadU32(moov, s + 4);
                    int p = s + 8;
                    for (uint i = 0; i < cnt && p + 8 <= e; i++, p += 8)
                    {
                        int off = ReadI32(moov, p + 4);
                        if (off != 0) t.NonZeroCtts += (int)ReadU32(moov, p);
                    }
                }
            });
        }

        private static double Percentile(double[] sorted, double p)
        {
            if (sorted.Length == 0) return 0;
            double idx = (sorted.Length - 1) * p;
            int lo = (int)Math.Floor(idx);
            int hi = Math.Min(sorted.Length - 1, lo + 1);
            double frac = idx - lo;
            return sorted[lo] * (1.0 - frac) + sorted[hi] * frac;
        }

        public static Mp4Report Analyze(string path, string csvOutPath)
        {
            Mp4Report rep = new Mp4Report();
            rep.Path = path;
            try
            {
                FileInfo fi = new FileInfo(path);
                if (!fi.Exists)
                {
                    rep.Error = "File does not exist";
                    return rep;
                }
                rep.FileSizeBytes = fi.Length;

                byte[] moovData = null;
                byte[] hdrBuf = new byte[16];
                using (FileStream fs = new FileStream(path, FileMode.Open, FileAccess.Read, FileShare.ReadWrite))
                {
                    long len = fs.Length;
                    long pos = 0;
                    while (pos + 8 <= len)
                    {
                        fs.Seek(pos, SeekOrigin.Begin);
                        int got = fs.Read(hdrBuf, 0, 8);
                        if (got < 8) break;
                        ulong size = ReadU32(hdrBuf, 0);
                        string type = FourCc(hdrBuf, 4);
                        int hdrLen = 8;
                        if (size == 1)
                        {
                            got = fs.Read(hdrBuf, 8, 8);
                            if (got < 8) break;
                            size = ReadU64(hdrBuf, 8);
                            hdrLen = 16;
                        }
                        else if (size == 0)
                        {
                            size = (ulong)(len - pos);
                        }
                        if (size < (ulong)hdrLen || pos + (long)size > len) break;
                        if (type == "moof") rep.Fragmented = true;
                        if (type == "moov")
                        {
                            rep.HasMoov = true;
                            long bodyLen = (long)size - hdrLen;
                            if (bodyLen > 0 && bodyLen < 200 * 1024 * 1024)
                            {
                                moovData = new byte[bodyLen];
                                int off = 0;
                                while (off < moovData.Length)
                                {
                                    int r = fs.Read(moovData, off, moovData.Length - off);
                                    if (r <= 0) break;
                                    off += r;
                                }
                            }
                        }
                        pos += (long)size;
                    }
                }

                if (moovData == null)
                {
                    rep.Error = rep.Fragmented ? "Fragmented MP4 without finalized moov index" : "No moov atom found";
                    return rep;
                }

                List<TrackInfo> tracks = new List<TrackInfo>();
                ParseBoxContainer(moovData, 0, moovData.Length, delegate(string type, int s, int e)
                {
                    if (type == "trak")
                    {
                        TrackInfo ti = new TrackInfo();
                        ParseTrack(moovData, s, e, ti);
                        tracks.Add(ti);
                    }
                });

                TrackInfo vide = null;
                foreach (TrackInfo ti in tracks)
                {
                    if (ti.Handler == "vide" && vide == null) vide = ti;
                    if (ti.Handler == "soun")
                    {
                        rep.AudioTrackCount++;
                        if (ti.Timescale > 0)
                        {
                            double adur = ti.Duration / (double)ti.Timescale;
                            if (adur > rep.AudioDurationSec) rep.AudioDurationSec = adur;
                        }
                    }
                }

                if (vide == null)
                {
                    rep.Error = "No video track found in moov";
                    return rep;
                }

                rep.VideoCodec = vide.Codec;
                rep.Width = vide.Width;
                rep.Height = vide.Height;
                rep.VideoTimescale = vide.Timescale;
                rep.HasCtts = vide.HasCtts;
                rep.NonZeroCttsCount = vide.NonZeroCtts;

                List<double> deltas = new List<double>();
                double ts = vide.Timescale > 0 ? vide.Timescale : 1000.0;
                for (int i = 0; i < vide.SttsCounts.Count; i++)
                {
                    uint c = vide.SttsCounts[i];
                    double dMs = (vide.SttsDeltas[i] * 1000.0) / ts;
                    for (uint j = 0; j < c; j++)
                    {
                        deltas.Add(dMs);
                    }
                }

                rep.TotalFrames = deltas.Count;
                if (rep.TotalFrames == 0)
                {
                    rep.Error = rep.Fragmented ? "Fragmented MP4 (frames stored in moof/trun, file may not be finalized)" : "Zero video frames in stts";
                    return rep;
                }

                double totalMs = 0;
                for (int i = 0; i < deltas.Count; i++) totalMs += deltas[i];
                rep.VideoDurationSec = totalMs / 1000.0;
                if (rep.AudioTrackCount > 0)
                {
                    rep.AvDriftMs = (rep.VideoDurationSec - rep.AudioDurationSec) * 1000.0;
                }
                if (rep.VideoDurationSec > 0)
                {
                    rep.AvgFps = rep.TotalFrames / rep.VideoDurationSec;
                }

                long totalVideoBytes = 0;
                long keyBytes = 0;
                int keyBytesCount = 0;
                long deltaBytes = 0;
                int deltaBytesCount = 0;
                uint maxBytes = 0;
                for (int i = 0; i < vide.Sizes.Count; i++)
                {
                    uint sz = vide.Sizes[i];
                    totalVideoBytes += sz;
                    if (sz > maxBytes) maxBytes = sz;
                    if (vide.Keyframes.Contains(i))
                    {
                        keyBytes += sz;
                        keyBytesCount++;
                    }
                    else
                    {
                        deltaBytes += sz;
                        deltaBytesCount++;
                    }
                }
                rep.MaxFrameBytes = maxBytes;
                rep.KeyframeCount = vide.Keyframes.Count;
                if (keyBytesCount > 0) rep.AvgKeyBytes = (uint)(keyBytes / keyBytesCount);
                if (deltaBytesCount > 0) rep.AvgDeltaBytes = (uint)(deltaBytes / deltaBytesCount);
                if (rep.VideoDurationSec > 0)
                {
                    rep.VideoBitrateMbps = (totalVideoBytes * 8.0) / (rep.VideoDurationSec * 1000000.0);
                }

                double[] sorted = deltas.ToArray();
                Array.Sort(sorted);
                rep.MinDeltaMs = sorted[0];
                rep.P1DeltaMs = Percentile(sorted, 0.01);
                rep.P5DeltaMs = Percentile(sorted, 0.05);
                rep.P25DeltaMs = Percentile(sorted, 0.25);
                rep.P50DeltaMs = Percentile(sorted, 0.50);
                rep.MeanDeltaMs = totalMs / deltas.Count;
                rep.P75DeltaMs = Percentile(sorted, 0.75);
                rep.P95DeltaMs = Percentile(sorted, 0.95);
                rep.P99DeltaMs = Percentile(sorted, 0.99);
                rep.P999DeltaMs = Percentile(sorted, 0.999);
                rep.MaxDeltaMs = sorted[sorted.Length - 1];
                if (rep.P50DeltaMs > 0) rep.NominalFps = 1000.0 / rep.P50DeltaMs;
                if (rep.P99DeltaMs > 0) rep.OnePercentLowFps = 1000.0 / rep.P99DeltaMs;
                if (rep.P999DeltaMs > 0) rep.PointOnePercentLowFps = 1000.0 / rep.P999DeltaMs;

                double varSum = 0;
                double jitterSum = 0;
                for (int i = 0; i < deltas.Count; i++)
                {
                    double diff = deltas[i] - rep.MeanDeltaMs;
                    varSum += diff * diff;
                    if (i > 0) jitterSum += Math.Abs(deltas[i] - deltas[i - 1]);
                    double d = deltas[i];
                    if (d < 1.0) rep.HistLt1++;
                    else if (d < 8.0) rep.Hist1To8++;
                    else if (d < 14.0) rep.Hist8To14++;
                    else if (d < 18.0) rep.Hist14To18++;
                    else if (d < 25.0) rep.Hist18To25++;
                    else if (d < 35.0) rep.Hist25To35++;
                    else if (d < 55.0) rep.Hist35To55++;
                    else if (d < 100.0) rep.Hist55To100++;
                    else if (d < 250.0) rep.Hist100To250++;
                    else rep.HistGt250++;
                    if (d < 1.0) rep.TinyUnder1Ms++;
                    if (d < 5.0) rep.MicroUnder5Ms++;
                }
                rep.StdDevMs = Math.Sqrt(varSum / deltas.Count);
                if (deltas.Count > 1) rep.MeanAbsJitterMs = jitterSum / (deltas.Count - 1);

                double refMs = rep.P50DeltaMs > 1.0 ? rep.P50DeltaMs : 16.667;
                double[] cumMs = new double[deltas.Count];
                double running = 0;
                List<int> spikeIndices = new List<int>();
                List<FrameSpike> spikes = new List<FrameSpike>();

                for (int i = 0; i < deltas.Count; i++)
                {
                    cumMs[i] = running;
                    double d = deltas[i];
                    running += d;
                    bool isKey = vide.Keyframes.Contains(i);
                    bool nearKey = isKey || vide.Keyframes.Contains(i - 1) || vide.Keyframes.Contains(i + 1);
                    if (d > refMs * 1.5)
                    {
                        rep.DropsOver1_5x++;
                        spikeIndices.Add(i);
                        if (isKey) rep.SpikesOnKeyframe++;
                        if (nearKey) rep.SpikesNearKeyframe++;
                    }
                    if (d > refMs * 2.0) rep.DropsOver2x++;
                    if (d > refMs * 3.0) rep.DropsOver3x++;

                    FrameSpike sp = new FrameSpike();
                    sp.Index = i;
                    sp.TimeSec = cumMs[i] / 1000.0;
                    sp.DeltaMs = d;
                    sp.RatioToMedian = d / refMs;
                    sp.SizeBytes = i < vide.Sizes.Count ? vide.Sizes[i] : 0;
                    sp.IsKey = isKey;
                    spikes.Add(sp);
                }

                // Compute GOP length min/max
                List<int> kfList = new List<int>(vide.Keyframes);
                kfList.Sort();
                if (kfList.Count >= 2)
                {
                    double minG = double.MaxValue, maxG = 0;
                    for (int k = 1; k < kfList.Count; k++)
                    {
                        int a = kfList[k - 1];
                        int b = kfList[k];
                        if (a >= 0 && b < cumMs.Length)
                        {
                            double g = (cumMs[b] - cumMs[a]) / 1000.0;
                            if (g < minG) minG = g;
                            if (g > maxG) maxG = g;
                        }
                    }
                    if (minG < double.MaxValue) rep.MinGopSec = minG;
                    rep.MaxGopSec = maxG;
                }

                // Detect periodic spike spacing (classic beat frequency / vblank phase drift)
                if (spikeIndices.Count >= 4)
                {
                    List<int> gaps = new List<int>();
                    for (int i = 1; i < spikeIndices.Count; i++) gaps.Add(spikeIndices[i] - spikeIndices[i - 1]);
                    gaps.Sort();
                    int medGap = gaps[gaps.Count / 2];
                    int close = 0;
                    foreach (int g in gaps)
                    {
                        if (Math.Abs(g - medGap) <= Math.Max(2, medGap / 5)) close++;
                    }
                    double frac = close / (double)gaps.Count;
                    if (frac >= 0.45 && medGap >= 2)
                    {
                        rep.BeatPatternHint = string.Format("PERIODIC every ~{0} frames ({1:F0}% of spikes match)", medGap, frac * 100.0);
                    }
                    else
                    {
                        rep.BeatPatternHint = "Irregular / bursty";
                    }
                }
                else
                {
                    rep.BeatPatternHint = "Too few spikes to evaluate";
                }

                int f20 = Math.Min(20, deltas.Count);
                rep.First20DeltasMs = new double[f20];
                for (int i = 0; i < f20; i++) rep.First20DeltasMs[i] = Math.Round(deltas[i], 3);

                spikes.Sort(delegate(FrameSpike a, FrameSpike b) { return b.DeltaMs.CompareTo(a.DeltaMs); });
                int w20 = Math.Min(20, spikes.Count);
                rep.Worst20Spikes = new FrameSpike[w20];
                for (int i = 0; i < w20; i++) rep.Worst20Spikes[i] = spikes[i];

                // Compute 0-100 smoothness score (higher is smoother)
                double drop15Pct = (rep.DropsOver1_5x * 100.0) / rep.TotalFrames;
                double drop2Pct = (rep.DropsOver2x * 100.0) / rep.TotalFrames;
                double tinyPct = (rep.TinyUnder1Ms * 100.0) / rep.TotalFrames;
                double penalty = drop15Pct * 3.0 + drop2Pct * 6.0 + tinyPct * 2.0 + Math.Min(25.0, rep.MeanAbsJitterMs * 1.2);
                if (rep.MaxDeltaMs > 100.0) penalty += 10.0;
                if (rep.MaxDeltaMs > 250.0) penalty += 15.0;
                rep.SmoothnessScore = Math.Max(0.0, Math.Min(100.0, 100.0 - penalty));

                if (!string.IsNullOrEmpty(csvOutPath))
                {
                    using (StreamWriter sw = new StreamWriter(csvOutPath, false, Encoding.UTF8))
                    {
                        sw.WriteLine("frame_idx,pts_ms,delta_ms,size_bytes,is_key");
                        for (int i = 0; i < deltas.Count; i++)
                        {
                            uint sz = i < vide.Sizes.Count ? vide.Sizes[i] : 0;
                            int key = vide.Keyframes.Contains(i) ? 1 : 0;
                            sw.WriteLine(string.Format("{0},{1:F3},{2:F3},{3},{4}", i, cumMs[i], deltas[i], sz, key));
                        }
                    }
                }
            }
            catch (Exception ex)
            {
                rep.Error = ex.Message;
            }
            return rep;
        }
    }

    // -------------------------------------------------------------------------
    // Native DXGI / D3D11 / VideoProcessor / Desktop Duplication / AMD AMF Probe
    // -------------------------------------------------------------------------
    [StructLayout(LayoutKind.Sequential)]
    public struct LUID
    {
        public uint LowPart;
        public int HighPart;
    }

    [StructLayout(LayoutKind.Sequential)]
    public struct RECT
    {
        public int Left;
        public int Top;
        public int Right;
        public int Bottom;
    }

    [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)]
    public struct DXGI_ADAPTER_DESC1
    {
        [MarshalAs(UnmanagedType.ByValTStr, SizeConst = 128)]
        public string Description;
        public uint VendorId;
        public uint DeviceId;
        public uint SubSysId;
        public uint Revision;
        public UIntPtr DedicatedVideoMemory;
        public UIntPtr DedicatedSystemMemory;
        public UIntPtr SharedSystemMemory;
        public LUID AdapterLuid;
        public uint Flags;
    }

    [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)]
    public struct DXGI_OUTPUT_DESC
    {
        [MarshalAs(UnmanagedType.ByValTStr, SizeConst = 32)]
        public string DeviceName;
        public RECT DesktopCoordinates;
        public int AttachedToDesktop;
        public int Rotation;
        public IntPtr Monitor;
    }

    [StructLayout(LayoutKind.Sequential)]
    public struct DXGI_OUTDUPL_POINTER_POSITION
    {
        public int X;
        public int Y;
        public int Visible;
    }

    [StructLayout(LayoutKind.Sequential)]
    public struct DXGI_OUTDUPL_FRAME_INFO
    {
        public long LastPresentTime;
        public long LastMouseUpdateTime;
        public uint AccumulatedFrames;
        public int RectsCoalesced;
        public int ProtectedContentMaskedOut;
        public DXGI_OUTDUPL_POINTER_POSITION PointerPosition;
        public uint TotalMetadataBufferSize;
        public uint PointerShapeBufferSize;
    }

    [StructLayout(LayoutKind.Sequential)]
    public struct DXGI_SAMPLE_DESC
    {
        public uint Count;
        public uint Quality;
    }

    [StructLayout(LayoutKind.Sequential)]
    public struct DXGI_RATIONAL
    {
        public uint Numerator;
        public uint Denominator;
    }

    [StructLayout(LayoutKind.Sequential)]
    public struct D3D11_TEXTURE2D_DESC
    {
        public uint Width;
        public uint Height;
        public uint MipLevels;
        public uint ArraySize;
        public uint Format;
        public DXGI_SAMPLE_DESC SampleDesc;
        public uint Usage;
        public uint BindFlags;
        public uint CPUAccessFlags;
        public uint MiscFlags;
    }

    [StructLayout(LayoutKind.Sequential)]
    public struct D3D11_VIDEO_PROCESSOR_CONTENT_DESC
    {
        public uint InputFrameFormat;
        public DXGI_RATIONAL InputFrameRate;
        public uint InputWidth;
        public uint InputHeight;
        public DXGI_RATIONAL OutputFrameRate;
        public uint OutputWidth;
        public uint OutputHeight;
        public uint Usage;
    }

    [StructLayout(LayoutKind.Sequential)]
    public struct D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC
    {
        public uint FourCC;
        public uint ViewDimension;
        public uint MipSlice;
        public uint ArraySlice;
    }

    [StructLayout(LayoutKind.Sequential)]
    public struct D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC
    {
        public uint ViewDimension;
        public uint MipSlice;
        public uint FirstArraySlice;
        public uint ArraySize;
    }

    [StructLayout(LayoutKind.Sequential)]
    public struct D3D11_VIDEO_PROCESSOR_STREAM
    {
        public int Enable;
        public uint OutputIndex;
        public uint InputFrameOrField;
        public uint PastFrames;
        public uint FutureFrames;
        public IntPtr ppPastSurfaces;
        public IntPtr pInputSurface;
        public IntPtr ppFutureSurfaces;
        public IntPtr ppPastSurfacesRight;
        public IntPtr pInputSurfaceRight;
        public IntPtr ppFutureSurfacesRight;
    }

    [StructLayout(LayoutKind.Sequential)]
    public struct AmfSize
    {
        public int Width;
        public int Height;
    }

    [StructLayout(LayoutKind.Sequential)]
    public struct AmfRate
    {
        public uint Num;
        public uint Den;
    }

    [StructLayout(LayoutKind.Explicit, Size = 24)]
    public struct AmfVariant
    {
        [FieldOffset(0)] public int Type;
        [FieldOffset(4)] public int Pad;
        [FieldOffset(8)] public byte BoolVal;
        [FieldOffset(8)] public long Int64Val;
        [FieldOffset(8)] public AmfSize SizeVal;
        [FieldOffset(8)] public AmfRate RateVal;
        [FieldOffset(8)] public IntPtr PtrVal;

        public static AmfVariant FromBool(bool v)
        {
            AmfVariant a = new AmfVariant();
            a.Type = 1;
            a.BoolVal = (byte)(v ? 1 : 0);
            return a;
        }
        public static AmfVariant FromI64(long v)
        {
            AmfVariant a = new AmfVariant();
            a.Type = 2;
            a.Int64Val = v;
            return a;
        }
        public static AmfVariant FromSize(int w, int h)
        {
            AmfVariant a = new AmfVariant();
            a.Type = 5;
            a.SizeVal.Width = w;
            a.SizeVal.Height = h;
            return a;
        }
        public static AmfVariant FromRate(uint n, uint d)
        {
            AmfVariant a = new AmfVariant();
            a.Type = 7;
            a.RateVal.Num = n;
            a.RateVal.Den = d;
            return a;
        }
    }

    public class AdapterOutputInfo
    {
        public string DeviceName { get; set; }
        public int Left { get; set; }
        public int Top { get; set; }
        public int Width { get; set; }
        public int Height { get; set; }
        public bool Attached { get; set; }
        public int Rotation { get; set; }
    }

    public class AdapterInfo
    {
        public int Index { get; set; }
        public string Description { get; set; }
        public string VendorIdHex { get; set; }
        public string DeviceIdHex { get; set; }
        public uint VendorId { get; set; }
        public uint DeviceId { get; set; }
        public double DedicatedVramMB { get; set; }
        public double SharedSysMemMB { get; set; }
        public string LuidHex { get; set; }
        public uint Flags { get; set; }
        public bool IsSoftware { get; set; }
        public List<AdapterOutputInfo> Outputs { get; set; }
    }

    public class DuplicationRunStats
    {
        public string Mode { get; set; }
        public double Seconds { get; set; }
        public int FramesAcquired { get; set; }
        public int PresentFrames { get; set; }
        public int MouseOnlyUpdates { get; set; }
        public int Timeouts { get; set; }
        public int AccessLost { get; set; }
        public int Acc1 { get; set; }
        public int Acc2 { get; set; }
        public int Acc3Plus { get; set; }
        public double EffectiveFps { get; set; }
        public double PresentDeltaMinMs { get; set; }
        public double PresentDeltaP50Ms { get; set; }
        public double PresentDeltaP95Ms { get; set; }
        public double PresentDeltaP99Ms { get; set; }
        public double PresentDeltaMaxMs { get; set; }
        public double AcquireWaitAvgMs { get; set; }
        public double AcquireWaitMaxMs { get; set; }
        public double WallDeltaP50Ms { get; set; }
        public double WallDeltaP95Ms { get; set; }
        public double WallDeltaMaxMs { get; set; }
        public int PresentGapsOver25Ms { get; set; }
        public int PresentGapsOver35Ms { get; set; }
        public double[] First20PresentDeltasMs { get; set; }
        public string Error { get; set; }
    }

    public class DuplicationProbeReport
    {
        public string AdapterName { get; set; }
        public string OutputName { get; set; }
        public DuplicationRunStats RawAcquire100 { get; set; }
        public DuplicationRunStats SlimFramesSimAcquire2 { get; set; }
        public string Error { get; set; }
    }

    public class AmfBenchRow
    {
        public string Label { get; set; }
        public string Codec { get; set; }
        public int Width { get; set; }
        public int Height { get; set; }
        public int Usage { get; set; }
        public int QualityPreset { get; set; }
        public bool Vbaq { get; set; }
        public bool FlushAfterConvert { get; set; }
        public int AsyncDepth { get; set; }
        public bool UseCqp { get; set; }
        public bool Ok { get; set; }
        public string Error { get; set; }
        public int FramesSubmitted { get; set; }
        public int FramesPulled { get; set; }
        public int Keyframes { get; set; }
        public int InputFullCount { get; set; }
        public int PtsMismatchCount { get; set; }
        public int PtsReorderedCount { get; set; }
        public double TotalSec { get; set; }
        public double EffectiveFps { get; set; }
        public double ConvertAvgMs { get; set; }
        public double ConvertP95Ms { get; set; }
        public double ConvertMaxMs { get; set; }
        public double WrapAvgMs { get; set; }
        public double SubmitAvgMs { get; set; }
        public double SubmitP95Ms { get; set; }
        public double SubmitMaxMs { get; set; }
        public double LatencyAvgMs { get; set; }
        public double LatencyP95Ms { get; set; }
        public double LatencyMaxMs { get; set; }
        public double WallP50Ms { get; set; }
        public double WallP95Ms { get; set; }
        public double WallMaxMs { get; set; }
        public double OutputMbps { get; set; }
        public int ExtraDataBytes { get; set; }
    }

    public class AmfProbeReport
    {
        public bool AmdAdapterFound { get; set; }
        public string AdapterName { get; set; }
        public bool DllLoaded { get; set; }
        public string DllError { get; set; }
        public string AmfVersionHex { get; set; }
        public string AmfVersionParsed { get; set; }
        public bool H264ComponentOk { get; set; }
        public bool HevcComponentOk { get; set; }
        public bool Av1ComponentOk { get; set; }
        public bool VideoProcessorOk { get; set; }
        public string Error { get; set; }
        public List<AmfBenchRow> Benchmarks { get; set; }
    }

    public static class NativeProbe
    {
        [DllImport("dxgi.dll")]
        private static extern int CreateDXGIFactory1(ref Guid riid, out IntPtr ppFactory);

        [DllImport("d3d11.dll")]
        private static extern int D3D11CreateDevice(
            IntPtr pAdapter, int driverType, IntPtr software, uint flags,
            IntPtr pFeatureLevels, uint featureLevels, uint sdkVersion,
            out IntPtr ppDevice, out int pFeatureLevel, out IntPtr ppImmediateContext);

        [DllImport("kernel32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
        private static extern IntPtr LoadLibraryExW(string lpLibFileName, IntPtr hFile, uint dwFlags);

        [DllImport("kernel32.dll", CharSet = CharSet.Ansi, SetLastError = true)]
        private static extern IntPtr GetProcAddress(IntPtr hModule, string procName);

        [DllImport("kernel32.dll")]
        private static extern bool FreeLibrary(IntPtr hModule);

        [DllImport("winmm.dll")]
        private static extern uint timeBeginPeriod(uint uPeriod);

        [DllImport("winmm.dll")]
        private static extern uint timeEndPeriod(uint uPeriod);

        [UnmanagedFunctionPointer(CallingConvention.StdCall)] private delegate int FnQueryInterface(IntPtr self, ref Guid iid, out IntPtr obj);
        [UnmanagedFunctionPointer(CallingConvention.StdCall)] private delegate uint FnRelease(IntPtr self);
        [UnmanagedFunctionPointer(CallingConvention.StdCall)] private delegate int FnEnumAdapters1(IntPtr self, uint idx, out IntPtr adapter);
        [UnmanagedFunctionPointer(CallingConvention.StdCall)] private delegate int FnGetDesc1(IntPtr self, out DXGI_ADAPTER_DESC1 desc);
        [UnmanagedFunctionPointer(CallingConvention.StdCall)] private delegate int FnEnumOutputs(IntPtr self, uint idx, out IntPtr output);
        [UnmanagedFunctionPointer(CallingConvention.StdCall)] private delegate int FnOutputGetDesc(IntPtr self, out DXGI_OUTPUT_DESC desc);
        [UnmanagedFunctionPointer(CallingConvention.StdCall)] private delegate int FnDuplicateOutput(IntPtr self, IntPtr device, out IntPtr dup);
        [UnmanagedFunctionPointer(CallingConvention.StdCall)] private delegate int FnAcquireNextFrame(IntPtr self, uint timeoutMs, out DXGI_OUTDUPL_FRAME_INFO info, out IntPtr resource);
        [UnmanagedFunctionPointer(CallingConvention.StdCall)] private delegate int FnReleaseFrame(IntPtr self);
        [UnmanagedFunctionPointer(CallingConvention.StdCall)] private delegate int FnCreateTexture2D(IntPtr self, ref D3D11_TEXTURE2D_DESC desc, IntPtr initData, out IntPtr tex);
        [UnmanagedFunctionPointer(CallingConvention.StdCall)] private delegate void FnCopyResource(IntPtr self, IntPtr dst, IntPtr src);
        [UnmanagedFunctionPointer(CallingConvention.StdCall)] private delegate void FnFlush(IntPtr self);

        [UnmanagedFunctionPointer(CallingConvention.StdCall)] private delegate int FnCreateVPEnum(IntPtr self, ref D3D11_VIDEO_PROCESSOR_CONTENT_DESC desc, out IntPtr enumerator);
        [UnmanagedFunctionPointer(CallingConvention.StdCall)] private delegate int FnCreateVP(IntPtr self, IntPtr enumerator, uint rateConvIdx, out IntPtr vp);
        [UnmanagedFunctionPointer(CallingConvention.StdCall)] private delegate int FnCreateVPIView(IntPtr self, IntPtr res, IntPtr enumerator, ref D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC desc, out IntPtr view);
        [UnmanagedFunctionPointer(CallingConvention.StdCall)] private delegate int FnCreateVPOView(IntPtr self, IntPtr res, IntPtr enumerator, ref D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC desc, out IntPtr view);
        [UnmanagedFunctionPointer(CallingConvention.StdCall)] private delegate void FnVPSetAutoProc(IntPtr self, IntPtr vp, uint idx, int enable);
        [UnmanagedFunctionPointer(CallingConvention.StdCall)] private delegate void FnVPSetColorSpace(IntPtr self, IntPtr vp, uint idx, ref uint cs);
        [UnmanagedFunctionPointer(CallingConvention.StdCall)] private delegate void FnVPSetOutColorSpace(IntPtr self, IntPtr vp, ref uint cs);
        [UnmanagedFunctionPointer(CallingConvention.StdCall)] private delegate int FnVPBlt(IntPtr self, IntPtr vp, IntPtr outView, uint outFrame, uint streamCount, ref D3D11_VIDEO_PROCESSOR_STREAM stream);

        [UnmanagedFunctionPointer(CallingConvention.Cdecl)] private delegate int FnAmfQueryVersion(out ulong ver);
        [UnmanagedFunctionPointer(CallingConvention.Cdecl)] private delegate int FnAmfInit(ulong ver, out IntPtr factory);
        [UnmanagedFunctionPointer(CallingConvention.StdCall)] private delegate int FnAmfCreateContext(IntPtr factory, out IntPtr ctx);
        [UnmanagedFunctionPointer(CallingConvention.StdCall)] private delegate int FnAmfCreateComponent(IntPtr factory, IntPtr ctx, [MarshalAs(UnmanagedType.LPWStr)] string id, out IntPtr comp);
        [UnmanagedFunctionPointer(CallingConvention.StdCall)] private delegate int FnAmfRelease(IntPtr self);
        [UnmanagedFunctionPointer(CallingConvention.StdCall)] private delegate int FnAmfQueryInterface(IntPtr self, ref Guid iid, out IntPtr outObj);
        [UnmanagedFunctionPointer(CallingConvention.StdCall)] private delegate int FnAmfTerminate(IntPtr self);
        [UnmanagedFunctionPointer(CallingConvention.StdCall)] private delegate int FnAmfInitDX11(IntPtr self, IntPtr dev, int dxVer);
        [UnmanagedFunctionPointer(CallingConvention.StdCall)] private delegate int FnAmfCreateSurfaceDX11(IntPtr self, IntPtr tex, out IntPtr surf, IntPtr observer);
        [UnmanagedFunctionPointer(CallingConvention.StdCall)] private delegate int FnAmfSetProp(IntPtr self, [MarshalAs(UnmanagedType.LPWStr)] string name, ref AmfVariant val);
        [UnmanagedFunctionPointer(CallingConvention.StdCall)] private delegate int FnAmfGetProp(IntPtr self, [MarshalAs(UnmanagedType.LPWStr)] string name, out AmfVariant val);
        [UnmanagedFunctionPointer(CallingConvention.StdCall)] private delegate int FnAmfInitComp(IntPtr self, int fmt, int w, int h);
        [UnmanagedFunctionPointer(CallingConvention.StdCall)] private delegate int FnAmfDrain(IntPtr self);
        [UnmanagedFunctionPointer(CallingConvention.StdCall)] private delegate int FnAmfSubmitInput(IntPtr self, IntPtr data);
        [UnmanagedFunctionPointer(CallingConvention.StdCall)] private delegate int FnAmfQueryOutput(IntPtr self, out IntPtr data);
        [UnmanagedFunctionPointer(CallingConvention.StdCall)] private delegate int FnAmfGetCaps(IntPtr self, out IntPtr caps);
        [UnmanagedFunctionPointer(CallingConvention.StdCall)] private delegate int FnAmfGetDataType(IntPtr self);
        [UnmanagedFunctionPointer(CallingConvention.StdCall)] private delegate void FnAmfSetPts(IntPtr self, long pts);
        [UnmanagedFunctionPointer(CallingConvention.StdCall)] private delegate long FnAmfGetPts(IntPtr self);
        [UnmanagedFunctionPointer(CallingConvention.StdCall)] private delegate void FnAmfSetDur(IntPtr self, long dur);
        [UnmanagedFunctionPointer(CallingConvention.StdCall)] private delegate UIntPtr FnAmfGetSize(IntPtr self);

        private static readonly Guid IID_IDXGIFactory1 = new Guid("770aae78-f26f-4dba-a829-253c83d1b387");
        private static readonly Guid IID_IDXGIOutput1 = new Guid("00cddea8-939b-4b83-a340-a685226666cc");
        private static readonly Guid IID_ID3D11VideoDevice = new Guid("10EC4D5B-975A-4689-B9E4-D0AAC30FE333");
        private static readonly Guid IID_ID3D11VideoContext = new Guid("61F21C45-3C0E-4a74-9CEA-67100D9AD5E4");
        private static readonly Guid IID_AMFBuffer = new Guid(0xb04b7248, 0xb6f0, 0x4321, 0xb6, 0x91, 0xba, 0xa4, 0x74, 0x0f, 0x9f, 0xcb);

        private static IntPtr Vtbl(IntPtr obj, int slot)
        {
            IntPtr vtbl = Marshal.ReadIntPtr(obj);
            return Marshal.ReadIntPtr(vtbl, slot * IntPtr.Size);
        }

        private static void SafeRelease(ref IntPtr obj)
        {
            if (obj != IntPtr.Zero)
            {
                FnRelease rel = (FnRelease)Marshal.GetDelegateForFunctionPointer(Vtbl(obj, 2), typeof(FnRelease));
                rel(obj);
                obj = IntPtr.Zero;
            }
        }

        private static void SafeAmfRelease(ref IntPtr obj)
        {
            if (obj != IntPtr.Zero)
            {
                FnAmfRelease rel = (FnAmfRelease)Marshal.GetDelegateForFunctionPointer(Vtbl(obj, 1), typeof(FnAmfRelease));
                rel(obj);
                obj = IntPtr.Zero;
            }
        }

        private static int QueryIface(IntPtr obj, Guid iid, out IntPtr result)
        {
            FnQueryInterface qi = (FnQueryInterface)Marshal.GetDelegateForFunctionPointer(Vtbl(obj, 0), typeof(FnQueryInterface));
            Guid g = iid;
            return qi(obj, ref g, out result);
        }

        private static double Pct(List<double> list, double p)
        {
            if (list.Count == 0) return 0;
            double[] arr = list.ToArray();
            Array.Sort(arr);
            return arr[(int)Math.Round((arr.Length - 1) * p)];
        }

        private static double Avg(List<double> list)
        {
            if (list.Count == 0) return 0;
            double s = 0;
            for (int i = 0; i < list.Count; i++) s += list[i];
            return s / list.Count;
        }

        private static double Max(List<double> list)
        {
            if (list.Count == 0) return 0;
            double m = list[0];
            for (int i = 1; i < list.Count; i++) if (list[i] > m) m = list[i];
            return m;
        }

        public static List<AdapterInfo> EnumerateDxgi()
        {
            List<AdapterInfo> result = new List<AdapterInfo>();
            IntPtr factory = IntPtr.Zero;
            Guid g = IID_IDXGIFactory1;
            if (CreateDXGIFactory1(ref g, out factory) != 0 || factory == IntPtr.Zero) return result;
            try
            {
                FnEnumAdapters1 enumAdap = (FnEnumAdapters1)Marshal.GetDelegateForFunctionPointer(Vtbl(factory, 12), typeof(FnEnumAdapters1));
                for (uint i = 0; i < 16; i++)
                {
                    IntPtr adap = IntPtr.Zero;
                    if (enumAdap(factory, i, out adap) != 0 || adap == IntPtr.Zero) break;
                    try
                    {
                        FnGetDesc1 gd = (FnGetDesc1)Marshal.GetDelegateForFunctionPointer(Vtbl(adap, 10), typeof(FnGetDesc1));
                        DXGI_ADAPTER_DESC1 desc;
                        if (gd(adap, out desc) != 0) continue;
                        AdapterInfo ai = new AdapterInfo();
                        ai.Index = (int)i;
                        ai.Description = desc.Description;
                        ai.VendorId = desc.VendorId;
                        ai.DeviceId = desc.DeviceId;
                        ai.VendorIdHex = string.Format("0x{0:X4}", desc.VendorId);
                        ai.DeviceIdHex = string.Format("0x{0:X4}", desc.DeviceId);
                        ai.DedicatedVramMB = desc.DedicatedVideoMemory.ToUInt64() / (1024.0 * 1024.0);
                        ai.SharedSysMemMB = desc.SharedSystemMemory.ToUInt64() / (1024.0 * 1024.0);
                        ai.LuidHex = string.Format("{0:X8}:{1:X8}", desc.AdapterLuid.HighPart, desc.AdapterLuid.LowPart);
                        ai.Flags = desc.Flags;
                        ai.IsSoftware = ((desc.Flags & 2) != 0) || (desc.VendorId == 0x1414);
                        ai.Outputs = new List<AdapterOutputInfo>();

                        FnEnumOutputs eo = (FnEnumOutputs)Marshal.GetDelegateForFunctionPointer(Vtbl(adap, 7), typeof(FnEnumOutputs));
                        for (uint j = 0; j < 16; j++)
                        {
                            IntPtr outp = IntPtr.Zero;
                            if (eo(adap, j, out outp) != 0 || outp == IntPtr.Zero) break;
                            try
                            {
                                FnOutputGetDesc od = (FnOutputGetDesc)Marshal.GetDelegateForFunctionPointer(Vtbl(outp, 7), typeof(FnOutputGetDesc));
                                DXGI_OUTPUT_DESC odesc;
                                if (od(outp, out odesc) == 0)
                                {
                                    AdapterOutputInfo oi = new AdapterOutputInfo();
                                    oi.DeviceName = odesc.DeviceName;
                                    oi.Left = odesc.DesktopCoordinates.Left;
                                    oi.Top = odesc.DesktopCoordinates.Top;
                                    oi.Width = odesc.DesktopCoordinates.Right - odesc.DesktopCoordinates.Left;
                                    oi.Height = odesc.DesktopCoordinates.Bottom - odesc.DesktopCoordinates.Top;
                                    oi.Attached = odesc.AttachedToDesktop != 0;
                                    oi.Rotation = odesc.Rotation;
                                    ai.Outputs.Add(oi);
                                }
                            }
                            finally
                            {
                                SafeRelease(ref outp);
                            }
                        }
                        result.Add(ai);
                    }
                    finally
                    {
                        SafeRelease(ref adap);
                    }
                }
            }
            finally
            {
                SafeRelease(ref factory);
            }
            return result;
        }

        private static DuplicationRunStats RunDupLoop(IntPtr dup, double seconds, bool slimFramesSim)
        {
            DuplicationRunStats st = new DuplicationRunStats();
            st.Mode = slimFramesSim ? "SlimFramesSim(Acquire2+Sleep)" : "Raw(Acquire100)";
            st.Seconds = seconds;
            FnAcquireNextFrame acq = (FnAcquireNextFrame)Marshal.GetDelegateForFunctionPointer(Vtbl(dup, 8), typeof(FnAcquireNextFrame));
            FnReleaseFrame rel = (FnReleaseFrame)Marshal.GetDelegateForFunctionPointer(Vtbl(dup, 14), typeof(FnReleaseFrame));

            double freq = Stopwatch.Frequency;
            long targetIntervalTicks = (long)(freq / 60.0);
            Stopwatch sw = Stopwatch.StartNew();
            long endTicks = (long)(seconds * freq);
            long nextTicks = 0;
            long sleepUntilTicks = 0;
            int timeouts = 0;
            long lastPresent = 0;
            long lastPresentWall = 0;
            List<double> pDeltas = new List<double>();
            List<double> wDeltas = new List<double>();
            List<double> waits = new List<double>();

            while (sw.ElapsedTicks < endTicks)
            {
                if (slimFramesSim)
                {
                    long now = sw.ElapsedTicks;
                    if (sleepUntilTicks > now)
                    {
                        double remMs = (sleepUntilTicks - now) * 1000.0 / freq;
                        int sleepMs = (int)Math.Min(100.0, remMs);
                        if (sleepMs > 0) Thread.Sleep(sleepMs);
                        continue;
                    }
                }

                uint timeoutMs = slimFramesSim ? 2u : 100u;
                DXGI_OUTDUPL_FRAME_INFO info;
                IntPtr res = IntPtr.Zero;
                long t0 = sw.ElapsedTicks;
                int hr = acq(dup, timeoutMs, out info, out res);
                long t1 = sw.ElapsedTicks;
                waits.Add((t1 - t0) * 1000.0 / freq);

                if (hr == unchecked((int)0x887A0027)) // DXGI_ERROR_WAIT_TIMEOUT
                {
                    st.Timeouts++;
                    if (slimFramesSim)
                    {
                        timeouts++;
                        if (timeouts <= 4)
                        {
                            sleepUntilTicks = t1 + (long)(freq * 0.001);
                        }
                        else
                        {
                            sleepUntilTicks = t1 + targetIntervalTicks;
                            nextTicks = sleepUntilTicks;
                        }
                    }
                    continue;
                }
                if (hr == unchecked((int)0x887A0026) || hr == unchecked((int)0x887A0001)) // ACCESS_LOST / INVALID_CALL
                {
                    st.AccessLost++;
                    break;
                }
                if (hr != 0)
                {
                    st.Error = string.Format("AcquireNextFrame failed 0x{0:X8}", hr);
                    break;
                }

                timeouts = 0;
                st.FramesAcquired++;
                if (info.AccumulatedFrames <= 1) st.Acc1++;
                else if (info.AccumulatedFrames == 2) st.Acc2++;
                else st.Acc3Plus++;

                if (info.LastPresentTime == 0)
                {
                    st.MouseOnlyUpdates++;
                }
                else
                {
                    st.PresentFrames++;
                    if (lastPresent != 0 && info.LastPresentTime > lastPresent)
                    {
                        double dMs = (info.LastPresentTime - lastPresent) * 1000.0 / freq;
                        pDeltas.Add(dMs);
                        if (dMs > 25.0) st.PresentGapsOver25Ms++;
                        if (dMs > 35.0) st.PresentGapsOver35Ms++;
                    }
                    if (lastPresentWall != 0 && t1 > lastPresentWall)
                    {
                        wDeltas.Add((t1 - lastPresentWall) * 1000.0 / freq);
                    }
                    lastPresent = info.LastPresentTime;
                    lastPresentWall = t1;
                }

                SafeRelease(ref res);
                rel(dup);

                if (slimFramesSim)
                {
                    if (info.LastPresentTime == 0)
                    {
                        sleepUntilTicks = t1 + (long)(freq * 0.004);
                    }
                    else
                    {
                        nextTicks += targetIntervalTicks;
                        if (nextTicks <= t1)
                        {
                            nextTicks += targetIntervalTicks;
                            if (nextTicks <= t1) nextTicks = t1 + targetIntervalTicks;
                        }
                        sleepUntilTicks = nextTicks;
                    }
                }
            }

            double elapsedSec = sw.Elapsed.TotalSeconds;
            if (elapsedSec > 0) st.EffectiveFps = st.PresentFrames / elapsedSec;
            st.AcquireWaitAvgMs = Avg(waits);
            st.AcquireWaitMaxMs = Max(waits);
            if (pDeltas.Count > 0)
            {
                st.PresentDeltaMinMs = Pct(pDeltas, 0.0);
                st.PresentDeltaP50Ms = Pct(pDeltas, 0.50);
                st.PresentDeltaP95Ms = Pct(pDeltas, 0.95);
                st.PresentDeltaP99Ms = Pct(pDeltas, 0.99);
                st.PresentDeltaMaxMs = Pct(pDeltas, 1.0);
                int f20 = Math.Min(20, pDeltas.Count);
                st.First20PresentDeltasMs = new double[f20];
                for (int i = 0; i < f20; i++) st.First20PresentDeltasMs[i] = Math.Round(pDeltas[i], 2);
            }
            if (wDeltas.Count > 0)
            {
                st.WallDeltaP50Ms = Pct(wDeltas, 0.50);
                st.WallDeltaP95Ms = Pct(wDeltas, 0.95);
                st.WallDeltaMaxMs = Pct(wDeltas, 1.0);
            }
            return st;
        }

        public static DuplicationProbeReport ProbeDuplication(double totalSeconds)
        {
            DuplicationProbeReport rep = new DuplicationProbeReport();
            IntPtr factory = IntPtr.Zero, adap = IntPtr.Zero, outp = IntPtr.Zero, outp1 = IntPtr.Zero;
            IntPtr dev = IntPtr.Zero, ctx = IntPtr.Zero, dup = IntPtr.Zero;
            timeBeginPeriod(1);
            try
            {
                Guid g = IID_IDXGIFactory1;
                if (CreateDXGIFactory1(ref g, out factory) != 0)
                {
                    rep.Error = "CreateDXGIFactory1 failed";
                    return rep;
                }
                FnEnumAdapters1 enumAdap = (FnEnumAdapters1)Marshal.GetDelegateForFunctionPointer(Vtbl(factory, 12), typeof(FnEnumAdapters1));
                for (uint i = 0; i < 8; i++)
                {
                    IntPtr a = IntPtr.Zero;
                    if (enumAdap(factory, i, out a) != 0 || a == IntPtr.Zero) break;
                    FnEnumOutputs eo = (FnEnumOutputs)Marshal.GetDelegateForFunctionPointer(Vtbl(a, 7), typeof(FnEnumOutputs));
                    IntPtr o = IntPtr.Zero;
                    if (eo(a, 0, out o) == 0 && o != IntPtr.Zero)
                    {
                        adap = a;
                        outp = o;
                        break;
                    }
                    SafeRelease(ref a);
                }
                if (adap == IntPtr.Zero || outp == IntPtr.Zero)
                {
                    rep.Error = "No DXGI output found";
                    return rep;
                }
                FnGetDesc1 gd = (FnGetDesc1)Marshal.GetDelegateForFunctionPointer(Vtbl(adap, 10), typeof(FnGetDesc1));
                DXGI_ADAPTER_DESC1 adesc;
                if (gd(adap, out adesc) == 0) rep.AdapterName = adesc.Description;
                FnOutputGetDesc od = (FnOutputGetDesc)Marshal.GetDelegateForFunctionPointer(Vtbl(outp, 7), typeof(FnOutputGetDesc));
                DXGI_OUTPUT_DESC odesc;
                if (od(outp, out odesc) == 0) rep.OutputName = odesc.DeviceName;

                int fl = 0;
                int hr = D3D11CreateDevice(adap, 0 /* UNKNOWN */, IntPtr.Zero, 0x20 | 0x800 /* BGRA | VIDEO */, IntPtr.Zero, 0, 7, out dev, out fl, out ctx);
                if (hr != 0)
                {
                    hr = D3D11CreateDevice(adap, 0, IntPtr.Zero, 0x20, IntPtr.Zero, 0, 7, out dev, out fl, out ctx);
                }
                if (hr != 0)
                {
                    rep.Error = string.Format("D3D11CreateDevice failed 0x{0:X8}", hr);
                    return rep;
                }
                if (QueryIface(outp, IID_IDXGIOutput1, out outp1) != 0)
                {
                    rep.Error = "QueryInterface IDXGIOutput1 failed";
                    return rep;
                }
                FnDuplicateOutput dupFn = (FnDuplicateOutput)Marshal.GetDelegateForFunctionPointer(Vtbl(outp1, 22), typeof(FnDuplicateOutput));
                hr = dupFn(outp1, dev, out dup);
                if (hr != 0)
                {
                    rep.Error = string.Format("DuplicateOutput failed 0x{0:X8} (another recorder, UAC, or rotated display?)", hr);
                    return rep;
                }
                double half = Math.Max(2.0, totalSeconds / 2.0);
                rep.RawAcquire100 = RunDupLoop(dup, half, false);
                rep.SlimFramesSimAcquire2 = RunDupLoop(dup, half, true);
            }
            catch (Exception ex)
            {
                rep.Error = ex.Message;
            }
            finally
            {
                SafeRelease(ref dup);
                SafeRelease(ref ctx);
                SafeRelease(ref dev);
                SafeRelease(ref outp1);
                SafeRelease(ref outp);
                SafeRelease(ref adap);
                SafeRelease(ref factory);
                timeEndPeriod(1);
            }
            return rep;
        }

        private static int AmfSetI64(FnAmfSetProp setProp, IntPtr comp, string name, long v)
        {
            AmfVariant var = AmfVariant.FromI64(v);
            return setProp(comp, name, ref var);
        }

        private static int AmfSetBool(FnAmfSetProp setProp, IntPtr comp, string name, bool v)
        {
            AmfVariant var = AmfVariant.FromBool(v);
            return setProp(comp, name, ref var);
        }

        private static int AmfSetSize(FnAmfSetProp setProp, IntPtr comp, string name, int w, int h)
        {
            AmfVariant var = AmfVariant.FromSize(w, h);
            return setProp(comp, name, ref var);
        }

        private static int AmfSetRate(FnAmfSetProp setProp, IntPtr comp, string name, uint n, uint d)
        {
            AmfVariant var = AmfVariant.FromRate(n, d);
            return setProp(comp, name, ref var);
        }

        private static int AmfGetExtraBytes(IntPtr comp, string propName)
        {
            FnAmfGetProp getProp = (FnAmfGetProp)Marshal.GetDelegateForFunctionPointer(Vtbl(comp, 4), typeof(FnAmfGetProp));
            AmfVariant val;
            if (getProp(comp, propName, out val) != 0 || val.Type != 12 || val.PtrVal == IntPtr.Zero) return 0;
            IntPtr owned = val.PtrVal;
            IntPtr buf = IntPtr.Zero;
            try
            {
                FnAmfQueryInterface qi = (FnAmfQueryInterface)Marshal.GetDelegateForFunctionPointer(Vtbl(owned, 2), typeof(FnAmfQueryInterface));
                Guid g = IID_AMFBuffer;
                if (qi(owned, ref g, out buf) != 0 || buf == IntPtr.Zero) return 0;
                FnAmfGetSize gs = (FnAmfGetSize)Marshal.GetDelegateForFunctionPointer(Vtbl(buf, 24), typeof(FnAmfGetSize));
                return (int)gs(buf).ToUInt64();
            }
            finally
            {
                SafeAmfRelease(ref buf);
                SafeAmfRelease(ref owned);
            }
        }

        private static bool AmfCheckComponent(IntPtr factory, IntPtr ctx, string id)
        {
            FnAmfCreateComponent cc = (FnAmfCreateComponent)Marshal.GetDelegateForFunctionPointer(Vtbl(factory, 1), typeof(FnAmfCreateComponent));
            IntPtr comp = IntPtr.Zero;
            if (cc(factory, ctx, id, out comp) != 0 || comp == IntPtr.Zero) return false;
            IntPtr caps = IntPtr.Zero;
            try
            {
                FnAmfGetCaps gc = (FnAmfGetCaps)Marshal.GetDelegateForFunctionPointer(Vtbl(comp, 26), typeof(FnAmfGetCaps));
                bool ok = (gc(comp, out caps) == 0 && caps != IntPtr.Zero);
                FnAmfTerminate term = (FnAmfTerminate)Marshal.GetDelegateForFunctionPointer(Vtbl(comp, 19), typeof(FnAmfTerminate));
                term(comp);
                return ok;
            }
            finally
            {
                SafeAmfRelease(ref caps);
                SafeAmfRelease(ref comp);
            }
        }

        private static AmfBenchRow RunAmfCase(
            IntPtr factory, IntPtr amfCtx, IntPtr dev, IntPtr d3dCtx, IntPtr vdev, IntPtr vctx,
            string label, string codec, int w, int h, int usage, int qpreset, bool vbaq, bool doFlush, int asyncDepth, bool useCqp, int frameCount)
        {
            AmfBenchRow row = new AmfBenchRow();
            row.Label = label;
            row.Codec = codec;
            row.Width = w;
            row.Height = h;
            row.Usage = usage;
            row.QualityPreset = qpreset;
            row.Vbaq = vbaq;
            row.FlushAfterConvert = doFlush;
            row.AsyncDepth = asyncDepth;
            row.UseCqp = useCqp;

            IntPtr comp = IntPtr.Zero;
            IntPtr bgra = IntPtr.Zero;
            IntPtr vpEnum = IntPtr.Zero;
            IntPtr vp = IntPtr.Zero;
            IntPtr inView = IntPtr.Zero;
            int ringSize = Math.Max(8, asyncDepth + 6);
            IntPtr[] nv12 = new IntPtr[ringSize];
            IntPtr[] outViews = new IntPtr[ringSize];

            try
            {
                D3D11_TEXTURE2D_DESC bgraDesc = new D3D11_TEXTURE2D_DESC();
                bgraDesc.Width = (uint)w; bgraDesc.Height = (uint)h; bgraDesc.MipLevels = 1; bgraDesc.ArraySize = 1;
                bgraDesc.Format = 87; // BGRA8_UNORM
                bgraDesc.SampleDesc.Count = 1; bgraDesc.Usage = 0; bgraDesc.BindFlags = 0x28; // RTV | SRV

                FnCreateTexture2D createTex = (FnCreateTexture2D)Marshal.GetDelegateForFunctionPointer(Vtbl(dev, 5), typeof(FnCreateTexture2D));
                int hr = createTex(dev, ref bgraDesc, IntPtr.Zero, out bgra);
                if (hr != 0) { row.Error = string.Format("Create BGRA tex failed 0x{0:X8}", hr); return row; }

                D3D11_VIDEO_PROCESSOR_CONTENT_DESC vpDesc = new D3D11_VIDEO_PROCESSOR_CONTENT_DESC();
                vpDesc.InputFrameFormat = 0;
                vpDesc.InputFrameRate.Numerator = 60; vpDesc.InputFrameRate.Denominator = 1;
                vpDesc.InputWidth = (uint)w; vpDesc.InputHeight = (uint)h;
                vpDesc.OutputFrameRate.Numerator = 60; vpDesc.OutputFrameRate.Denominator = 1;
                vpDesc.OutputWidth = (uint)w; vpDesc.OutputHeight = (uint)h;
                vpDesc.Usage = 1; // OPTIMAL_SPEED

                FnCreateVPEnum cve = (FnCreateVPEnum)Marshal.GetDelegateForFunctionPointer(Vtbl(vdev, 10), typeof(FnCreateVPEnum));
                FnCreateVP cvp = (FnCreateVP)Marshal.GetDelegateForFunctionPointer(Vtbl(vdev, 4), typeof(FnCreateVP));
                FnCreateVPIView civ = (FnCreateVPIView)Marshal.GetDelegateForFunctionPointer(Vtbl(vdev, 8), typeof(FnCreateVPIView));
                FnCreateVPOView cov = (FnCreateVPOView)Marshal.GetDelegateForFunctionPointer(Vtbl(vdev, 9), typeof(FnCreateVPOView));

                hr = cve(vdev, ref vpDesc, out vpEnum);
                if (hr != 0) { row.Error = string.Format("CreateVPEnum failed 0x{0:X8}", hr); return row; }
                hr = cvp(vdev, vpEnum, 0, out vp);
                if (hr != 0) { row.Error = string.Format("CreateVP failed 0x{0:X8}", hr); return row; }

                FnVPSetAutoProc setAp = (FnVPSetAutoProc)Marshal.GetDelegateForFunctionPointer(Vtbl(vctx, 37), typeof(FnVPSetAutoProc));
                FnVPSetColorSpace setInCs = (FnVPSetColorSpace)Marshal.GetDelegateForFunctionPointer(Vtbl(vctx, 28), typeof(FnVPSetColorSpace));
                FnVPSetOutColorSpace setOutCs = (FnVPSetOutColorSpace)Marshal.GetDelegateForFunctionPointer(Vtbl(vctx, 15), typeof(FnVPSetOutColorSpace));
                FnVPBlt vpBlt = (FnVPBlt)Marshal.GetDelegateForFunctionPointer(Vtbl(vctx, 53), typeof(FnVPBlt));
                setAp(vctx, vp, 0, 0);
                uint csIn = 0;
                uint csOut = (1u << 2) | (1u << 4);
                setInCs(vctx, vp, 0, ref csIn);
                setOutCs(vctx, vp, ref csOut);

                D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC ivDesc = new D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC();
                ivDesc.ViewDimension = 1; // TEXTURE2D
                hr = civ(vdev, bgra, vpEnum, ref ivDesc, out inView);
                if (hr != 0) { row.Error = string.Format("CreateVPIView failed 0x{0:X8}", hr); return row; }

                D3D11_TEXTURE2D_DESC nvDesc = new D3D11_TEXTURE2D_DESC();
                nvDesc.Width = (uint)w; nvDesc.Height = (uint)h; nvDesc.MipLevels = 1; nvDesc.ArraySize = 1;
                nvDesc.Format = 103; // NV12
                nvDesc.SampleDesc.Count = 1; nvDesc.Usage = 0; nvDesc.BindFlags = 0x28 | 0x400; // RTV|SRV|VIDEO_ENCODER
                D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC ovDesc = new D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC();
                ovDesc.ViewDimension = 1; // TEXTURE2D
                for (int i = 0; i < ringSize; i++)
                {
                    hr = createTex(dev, ref nvDesc, IntPtr.Zero, out nv12[i]);
                    if (hr != 0)
                    {
                        nvDesc.BindFlags = 0x28;
                        hr = createTex(dev, ref nvDesc, IntPtr.Zero, out nv12[i]);
                    }
                    if (hr != 0) { row.Error = string.Format("Create NV12 tex failed 0x{0:X8}", hr); return row; }
                    hr = cov(vdev, nv12[i], vpEnum, ref ovDesc, out outViews[i]);
                    if (hr != 0) { row.Error = string.Format("CreateVPOView failed 0x{0:X8}", hr); return row; }
                }

                string compId = (codec == "HEVC") ? "AMFVideoEncoderHW_HEVC" : "AMFVideoEncoderVCE_AVC";
                FnAmfCreateComponent cc = (FnAmfCreateComponent)Marshal.GetDelegateForFunctionPointer(Vtbl(factory, 1), typeof(FnAmfCreateComponent));
                int ares = cc(factory, amfCtx, compId, out comp);
                if (ares != 0 || comp == IntPtr.Zero) { row.Error = string.Format("CreateComponent failed ({0})", ares); return row; }

                FnAmfSetProp setProp = (FnAmfSetProp)Marshal.GetDelegateForFunctionPointer(Vtbl(comp, 3), typeof(FnAmfSetProp));
                if (codec == "H264")
                {
                    ares = AmfSetI64(setProp, comp, "Usage", usage);
                    if (ares != 0) { row.Error = string.Format("Set Usage failed ({0})", ares); return row; }
                    AmfSetI64(setProp, comp, "QualityPreset", qpreset);
                    AmfSetI64(setProp, comp, "Profile", 100);
                    ares = AmfSetSize(setProp, comp, "FrameSize", w, h);
                    if (ares != 0) { row.Error = string.Format("Set FrameSize failed ({0})", ares); return row; }
                    ares = AmfSetRate(setProp, comp, "FrameRate", 60, 1);
                    if (ares != 0) { row.Error = string.Format("Set FrameRate failed ({0})", ares); return row; }
                    AmfSetI64(setProp, comp, "IDRPeriod", 120);
                    AmfSetI64(setProp, comp, "HeaderInsertionSpacing", 120);
                    AmfSetI64(setProp, comp, "BPicturesPattern", 0);
                    AmfSetI64(setProp, comp, "OutColorProfile", 1);
                    AmfSetBool(setProp, comp, "FullRangeColor", false);
                    if (useCqp)
                    {
                        AmfSetBool(setProp, comp, "EnableVBAQ", false);
                        AmfSetI64(setProp, comp, "RateControlMethod", 0);
                        AmfSetI64(setProp, comp, "QPI", 23);
                        AmfSetI64(setProp, comp, "QPP", 23);
                    }
                    else
                    {
                        AmfSetI64(setProp, comp, "RateControlMethod", 2);
                        AmfSetI64(setProp, comp, "TargetBitrate", 12000000);
                        AmfSetI64(setProp, comp, "PeakBitrate", 18000000);
                        AmfSetBool(setProp, comp, "EnableVBAQ", vbaq);
                    }
                }
                else
                {
                    ares = AmfSetI64(setProp, comp, "HevcUsage", usage);
                    if (ares != 0) { row.Error = string.Format("Set HevcUsage failed ({0})", ares); return row; }
                    AmfSetI64(setProp, comp, "HevcQualityPreset", qpreset);
                    AmfSetI64(setProp, comp, "HevcProfile", 1);
                    ares = AmfSetSize(setProp, comp, "HevcFrameSize", w, h);
                    if (ares != 0) { row.Error = string.Format("Set HevcFrameSize failed ({0})", ares); return row; }
                    ares = AmfSetRate(setProp, comp, "HevcFrameRate", 60, 1);
                    if (ares != 0) { row.Error = string.Format("Set HevcFrameRate failed ({0})", ares); return row; }
                    AmfSetI64(setProp, comp, "HevcGOPSize", 120);
                    AmfSetI64(setProp, comp, "HevcGOPSPerIDR", 1);
                    AmfSetI64(setProp, comp, "HevcHeaderInsertionMode", 2);
                    AmfSetI64(setProp, comp, "HevcOutColorProfile", 1);
                    AmfSetI64(setProp, comp, "HevcNominalRange", 0);
                    AmfSetI64(setProp, comp, "HevcRateControlMethod", 2);
                    AmfSetI64(setProp, comp, "HevcTargetBitrate", 9000000);
                    AmfSetI64(setProp, comp, "HevcPeakBitrate", 13500000);
                    AmfSetBool(setProp, comp, "HevcEnableVBAQ", vbaq);
                }

                FnAmfInitComp initComp = (FnAmfInitComp)Marshal.GetDelegateForFunctionPointer(Vtbl(comp, 17), typeof(FnAmfInitComp));
                ares = initComp(comp, 1 /* AMF_SURFACE_NV12 */, w, h);
                if (ares != 0) { row.Error = string.Format("AMFComponent::Init failed ({0})", ares); return row; }

                row.ExtraDataBytes = AmfGetExtraBytes(comp, (codec == "HEVC") ? "HevcExtraData" : "ExtraData");

                FnAmfCreateSurfaceDX11 createSurf = (FnAmfCreateSurfaceDX11)Marshal.GetDelegateForFunctionPointer(Vtbl(amfCtx, 49), typeof(FnAmfCreateSurfaceDX11));
                FnAmfSubmitInput submitInput = (FnAmfSubmitInput)Marshal.GetDelegateForFunctionPointer(Vtbl(comp, 22), typeof(FnAmfSubmitInput));
                FnAmfQueryOutput queryOutput = (FnAmfQueryOutput)Marshal.GetDelegateForFunctionPointer(Vtbl(comp, 23), typeof(FnAmfQueryOutput));
                FnAmfDrain drain = (FnAmfDrain)Marshal.GetDelegateForFunctionPointer(Vtbl(comp, 20), typeof(FnAmfDrain));
                FnFlush d3dFlush = (FnFlush)Marshal.GetDelegateForFunctionPointer(Vtbl(d3dCtx, 111), typeof(FnFlush));

                List<double> convMs = new List<double>();
                List<double> wrapMs = new List<double>();
                List<double> subMs = new List<double>();
                List<double> latMs = new List<double>();
                List<double> wallMs = new List<double>();

                Dictionary<long, double> submitAtMs = new Dictionary<long, double>();
                Queue<long> expectedPts = new Queue<long>();
                long lastOutPts = -1;
                long totalOutBytes = 0;
                int inFlight = 0;
                long step = 10000000L / 60L;

                Stopwatch totalSw = Stopwatch.StartNew();
                Stopwatch opSw = new Stopwatch();
                Stopwatch frameSw = new Stopwatch();
                double freq = Stopwatch.Frequency;

                Action pollOut = delegate()
                {
                    while (true)
                    {
                        IntPtr outData = IntPtr.Zero;
                        int qr = queryOutput(comp, out outData);
                        if (qr == 0 && outData != IntPtr.Zero)
                        {
                            try
                            {
                                FnAmfGetPts gp = (FnAmfGetPts)Marshal.GetDelegateForFunctionPointer(Vtbl(outData, 20), typeof(FnAmfGetPts));
                                long opts = gp(outData);
                                double nowMs = totalSw.Elapsed.TotalMilliseconds;
                                if (submitAtMs.ContainsKey(opts))
                                {
                                    latMs.Add(nowMs - submitAtMs[opts]);
                                    submitAtMs.Remove(opts);
                                }
                                if (expectedPts.Count > 0)
                                {
                                    long exp = expectedPts.Dequeue();
                                    if (opts != exp) row.PtsMismatchCount++;
                                }
                                if (lastOutPts >= 0 && opts <= lastOutPts) row.PtsReorderedCount++;
                                lastOutPts = opts;

                                FnAmfGetProp gpr = (FnAmfGetProp)Marshal.GetDelegateForFunctionPointer(Vtbl(outData, 4), typeof(FnAmfGetProp));
                                AmfVariant kv;
                                if (gpr(outData, (codec == "HEVC") ? "HevcOutputDataType" : "OutputDataType", out kv) == 0 && kv.Type == 2 && kv.Int64Val == 0)
                                {
                                    row.Keyframes++;
                                }

                                FnAmfGetDataType gdt = (FnAmfGetDataType)Marshal.GetDelegateForFunctionPointer(Vtbl(outData, 17), typeof(FnAmfGetDataType));
                                IntPtr buf = outData;
                                bool relBuf = false;
                                if (gdt(outData) != 0)
                                {
                                    FnAmfQueryInterface qi = (FnAmfQueryInterface)Marshal.GetDelegateForFunctionPointer(Vtbl(outData, 2), typeof(FnAmfQueryInterface));
                                    Guid gb = IID_AMFBuffer;
                                    IntPtr b2 = IntPtr.Zero;
                                    if (qi(outData, ref gb, out b2) == 0 && b2 != IntPtr.Zero)
                                    {
                                        buf = b2;
                                        relBuf = true;
                                    }
                                }
                                if (buf != IntPtr.Zero)
                                {
                                    FnAmfGetSize gs = (FnAmfGetSize)Marshal.GetDelegateForFunctionPointer(Vtbl(buf, 24), typeof(FnAmfGetSize));
                                    totalOutBytes += (long)gs(buf).ToUInt64();
                                    if (relBuf) SafeAmfRelease(ref buf);
                                }

                                row.FramesPulled++;
                                if (inFlight > 0) inFlight--;
                            }
                            finally
                            {
                                SafeAmfRelease(ref outData);
                            }
                        }
                        else if (qr == 24 /* AMF_REPEAT */ || qr == 23 /* AMF_EOF */)
                        {
                            break;
                        }
                        else
                        {
                            break;
                        }
                    }
                };

                for (int i = 0; i < frameCount; i++)
                {
                    frameSw.Restart();
                    int slot = i % ringSize;

                    while (inFlight >= asyncDepth)
                    {
                        pollOut();
                        if (inFlight >= asyncDepth) Thread.Sleep(1);
                    }

                    D3D11_VIDEO_PROCESSOR_STREAM st = new D3D11_VIDEO_PROCESSOR_STREAM();
                    st.Enable = 1;
                    st.pInputSurface = inView;
                    opSw.Restart();
                    vpBlt(vctx, vp, outViews[slot], 0, 1, ref st);
                    if (doFlush) d3dFlush(d3dCtx);
                    convMs.Add(opSw.Elapsed.TotalMilliseconds);

                    IntPtr surf = IntPtr.Zero;
                    opSw.Restart();
                    int sr = createSurf(amfCtx, nv12[slot], out surf, IntPtr.Zero);
                    wrapMs.Add(opSw.Elapsed.TotalMilliseconds);
                    if (sr != 0 || surf == IntPtr.Zero) { row.Error = string.Format("CreateSurface failed ({0})", sr); return row; }

                    try
                    {
                        long pts = i * step;
                        FnAmfSetPts sp = (FnAmfSetPts)Marshal.GetDelegateForFunctionPointer(Vtbl(surf, 19), typeof(FnAmfSetPts));
                        FnAmfSetDur sd = (FnAmfSetDur)Marshal.GetDelegateForFunctionPointer(Vtbl(surf, 21), typeof(FnAmfSetDur));
                        sp(surf, pts);
                        sd(surf, step);
                        if (i == 0)
                        {
                            FnAmfSetProp sdp = (FnAmfSetProp)Marshal.GetDelegateForFunctionPointer(Vtbl(surf, 3), typeof(FnAmfSetProp));
                            if (codec == "H264")
                            {
                                AmfSetI64(sdp, surf, "ForcePictureType", 2);
                                AmfSetBool(sdp, surf, "InsertSPS", true);
                                AmfSetBool(sdp, surf, "InsertPPS", true);
                            }
                            else
                            {
                                AmfSetI64(sdp, surf, "HevcForcePictureType", 2);
                                AmfSetBool(sdp, surf, "HevcInsertHeader", true);
                            }
                        }

                        opSw.Restart();
                        long deadlineTicks = totalSw.ElapsedTicks + (long)(freq * 2.0);
                        while (true)
                        {
                            int sres = submitInput(comp, surf);
                            if (sres == 0 || sres == 44 /* NEED_MORE_INPUT */)
                            {
                                inFlight++;
                                row.FramesSubmitted++;
                                expectedPts.Enqueue(pts);
                                submitAtMs[pts] = totalSw.Elapsed.TotalMilliseconds;
                                break;
                            }
                            if (sres == 25 /* INPUT_FULL */)
                            {
                                row.InputFullCount++;
                                pollOut();
                                if (totalSw.ElapsedTicks >= deadlineTicks)
                                {
                                    row.Error = "AMF stayed INPUT_FULL for 2s";
                                    return row;
                                }
                                Thread.Sleep(1);
                            }
                            else
                            {
                                row.Error = string.Format("SubmitInput failed ({0})", sres);
                                return row;
                            }
                        }
                        subMs.Add(opSw.Elapsed.TotalMilliseconds);
                    }
                    finally
                    {
                        SafeAmfRelease(ref surf);
                    }
                    pollOut();
                    wallMs.Add(frameSw.Elapsed.TotalMilliseconds);
                }

                // Drain
                long drainDeadline = totalSw.ElapsedTicks + (long)(freq * 3.0);
                drain(comp);
                while (row.FramesPulled < row.FramesSubmitted && totalSw.ElapsedTicks < drainDeadline)
                {
                    pollOut();
                    if (row.FramesPulled < row.FramesSubmitted) Thread.Sleep(1);
                }
                totalSw.Stop();

                FnAmfTerminate term = (FnAmfTerminate)Marshal.GetDelegateForFunctionPointer(Vtbl(comp, 19), typeof(FnAmfTerminate));
                term(comp);

                row.Ok = true;
                row.TotalSec = totalSw.Elapsed.TotalSeconds;
                if (row.TotalSec > 0)
                {
                    row.EffectiveFps = row.FramesSubmitted / row.TotalSec;
                    row.OutputMbps = (totalOutBytes * 8.0) / (row.TotalSec * 1000000.0);
                }
                row.ConvertAvgMs = Avg(convMs); row.ConvertP95Ms = Pct(convMs, 0.95); row.ConvertMaxMs = Max(convMs);
                row.WrapAvgMs = Avg(wrapMs);
                row.SubmitAvgMs = Avg(subMs); row.SubmitP95Ms = Pct(subMs, 0.95); row.SubmitMaxMs = Max(subMs);
                row.LatencyAvgMs = Avg(latMs); row.LatencyP95Ms = Pct(latMs, 0.95); row.LatencyMaxMs = Max(latMs);
                row.WallP50Ms = Pct(wallMs, 0.50); row.WallP95Ms = Pct(wallMs, 0.95); row.WallMaxMs = Max(wallMs);
            }
            catch (Exception ex)
            {
                row.Error = ex.Message;
            }
            finally
            {
                SafeAmfRelease(ref comp);
                for (int i = 0; i < ringSize; i++)
                {
                    SafeRelease(ref outViews[i]);
                    SafeRelease(ref nv12[i]);
                }
                SafeRelease(ref inView);
                SafeRelease(ref vp);
                SafeRelease(ref vpEnum);
                SafeRelease(ref bgra);
            }
            return row;
        }

        public static AmfProbeReport ProbeAmf(bool includeHevc)
        {
            AmfProbeReport rep = new AmfProbeReport();
            rep.Benchmarks = new List<AmfBenchRow>();
            IntPtr factory = IntPtr.Zero, adap = IntPtr.Zero, dev = IntPtr.Zero, ctx = IntPtr.Zero;
            IntPtr vdev = IntPtr.Zero, vctx = IntPtr.Zero;
            IntPtr hMod = IntPtr.Zero, amfFactory = IntPtr.Zero, amfCtx = IntPtr.Zero;
            timeBeginPeriod(1);
            try
            {
                Guid g = IID_IDXGIFactory1;
                if (CreateDXGIFactory1(ref g, out factory) != 0)
                {
                    rep.Error = "CreateDXGIFactory1 failed";
                    return rep;
                }
                FnEnumAdapters1 enumAdap = (FnEnumAdapters1)Marshal.GetDelegateForFunctionPointer(Vtbl(factory, 12), typeof(FnEnumAdapters1));
                for (uint i = 0; i < 16; i++)
                {
                    IntPtr a = IntPtr.Zero;
                    if (enumAdap(factory, i, out a) != 0 || a == IntPtr.Zero) break;
                    FnGetDesc1 gd = (FnGetDesc1)Marshal.GetDelegateForFunctionPointer(Vtbl(a, 10), typeof(FnGetDesc1));
                    DXGI_ADAPTER_DESC1 desc;
                    if (gd(a, out desc) == 0 && desc.VendorId == 0x1002)
                    {
                        adap = a;
                        rep.AmdAdapterFound = true;
                        rep.AdapterName = desc.Description;
                        break;
                    }
                    SafeRelease(ref a);
                }
                if (!rep.AmdAdapterFound)
                {
                    return rep;
                }

                hMod = LoadLibraryExW("amfrt64.dll", IntPtr.Zero, 0x00000800 /* SYSTEM32 */);
                if (hMod == IntPtr.Zero) hMod = LoadLibraryExW("amfrt64.dll", IntPtr.Zero, 0x00001000 /* DEFAULT_DIRS */);
                if (hMod == IntPtr.Zero)
                {
                    rep.DllError = "LoadLibraryExW(amfrt64.dll) failed, Win32 err=" + Marshal.GetLastWin32Error();
                    return rep;
                }
                rep.DllLoaded = true;

                IntPtr pQv = GetProcAddress(hMod, "AMFQueryVersion");
                IntPtr pInit = GetProcAddress(hMod, "AMFInit");
                if (pQv == IntPtr.Zero || pInit == IntPtr.Zero)
                {
                    rep.DllError = "Missing AMFQueryVersion or AMFInit export";
                    return rep;
                }
                FnAmfQueryVersion qv = (FnAmfQueryVersion)Marshal.GetDelegateForFunctionPointer(pQv, typeof(FnAmfQueryVersion));
                FnAmfInit ainit = (FnAmfInit)Marshal.GetDelegateForFunctionPointer(pInit, typeof(FnAmfInit));
                ulong ver = 0;
                int res = qv(out ver);
                if (res != 0)
                {
                    rep.DllError = string.Format("AMFQueryVersion failed ({0})", res);
                    return rep;
                }
                rep.AmfVersionHex = string.Format("0x{0:X16}", ver);
                rep.AmfVersionParsed = string.Format("{0}.{1}.{2}.{3}", (ver >> 48) & 0xFFFF, (ver >> 32) & 0xFFFF, (ver >> 16) & 0xFFFF, ver & 0xFFFF);

                res = ainit(ver, out amfFactory);
                if (res != 0 || amfFactory == IntPtr.Zero)
                {
                    rep.DllError = string.Format("AMFInit failed ({0})", res);
                    return rep;
                }

                int fl = 0;
                int hr = D3D11CreateDevice(adap, 0, IntPtr.Zero, 0x20 | 0x800, IntPtr.Zero, 0, 7, out dev, out fl, out ctx);
                if (hr != 0) hr = D3D11CreateDevice(adap, 0, IntPtr.Zero, 0x20, IntPtr.Zero, 0, 7, out dev, out fl, out ctx);
                if (hr != 0) { rep.Error = string.Format("D3D11CreateDevice failed 0x{0:X8}", hr); return rep; }

                FnAmfCreateContext cc = (FnAmfCreateContext)Marshal.GetDelegateForFunctionPointer(Vtbl(amfFactory, 0), typeof(FnAmfCreateContext));
                res = cc(amfFactory, out amfCtx);
                if (res != 0 || amfCtx == IntPtr.Zero) { rep.Error = string.Format("AMF CreateContext failed ({0})", res); return rep; }

                FnAmfInitDX11 initDx11 = (FnAmfInitDX11)Marshal.GetDelegateForFunctionPointer(Vtbl(amfCtx, 18), typeof(FnAmfInitDX11));
                res = initDx11(amfCtx, dev, 110);
                if (res != 0) { rep.Error = string.Format("AMF InitDX11 failed ({0})", res); return rep; }

                rep.H264ComponentOk = AmfCheckComponent(amfFactory, amfCtx, "AMFVideoEncoderVCE_AVC");
                rep.HevcComponentOk = AmfCheckComponent(amfFactory, amfCtx, "AMFVideoEncoderHW_HEVC");
                rep.Av1ComponentOk = AmfCheckComponent(amfFactory, amfCtx, "AMFVideoEncoderHW_AV1");

                if (QueryIface(dev, IID_ID3D11VideoDevice, out vdev) != 0 || QueryIface(ctx, IID_ID3D11VideoContext, out vctx) != 0)
                {
                    rep.Error = "ID3D11VideoDevice or ID3D11VideoContext unavailable";
                    return rep;
                }
                rep.VideoProcessorOk = true;

                if (rep.H264ComponentOk)
                {
                    int n = 120;
                    rep.Benchmarks.Add(RunAmfCase(amfFactory, amfCtx, dev, ctx, vdev, vctx, "H264_1080p_Fast_U1_Q1",       "H264", 1920, 1080, 1, 1, true,  true,  4, false, n));
                    rep.Benchmarks.Add(RunAmfCase(amfFactory, amfCtx, dev, ctx, vdev, vctx, "H264_1080p_Bal_U2_Q0_DEF",    "H264", 1920, 1080, 2, 0, true,  true,  4, false, n));
                    rep.Benchmarks.Add(RunAmfCase(amfFactory, amfCtx, dev, ctx, vdev, vctx, "H264_1080p_Qual_U2_Q2",       "H264", 1920, 1080, 2, 2, true,  true,  4, false, n));
                    rep.Benchmarks.Add(RunAmfCase(amfFactory, amfCtx, dev, ctx, vdev, vctx, "H264_1080p_Trans_U0_Q0",      "H264", 1920, 1080, 0, 0, true,  true,  4, false, n));
                    rep.Benchmarks.Add(RunAmfCase(amfFactory, amfCtx, dev, ctx, vdev, vctx, "H264_1080p_Bal_NoVBAQ",       "H264", 1920, 1080, 2, 0, false, true,  4, false, n));
                    rep.Benchmarks.Add(RunAmfCase(amfFactory, amfCtx, dev, ctx, vdev, vctx, "H264_1080p_Bal_NoFlush",      "H264", 1920, 1080, 2, 0, true,  false, 4, false, n));
                    rep.Benchmarks.Add(RunAmfCase(amfFactory, amfCtx, dev, ctx, vdev, vctx, "H264_1080p_Bal_Depth8",       "H264", 1920, 1080, 2, 0, true,  true,  8, false, n));
                    rep.Benchmarks.Add(RunAmfCase(amfFactory, amfCtx, dev, ctx, vdev, vctx, "H264_1080p_Bal_CQP23",        "H264", 1920, 1080, 2, 0, false, true,  4, true,  n));
                    rep.Benchmarks.Add(RunAmfCase(amfFactory, amfCtx, dev, ctx, vdev, vctx, "H264_720p_Bal_U2_Q0",         "H264", 1280, 720,  2, 0, true,  true,  4, false, n));
                }
                if (includeHevc && rep.HevcComponentOk)
                {
                    rep.Benchmarks.Add(RunAmfCase(amfFactory, amfCtx, dev, ctx, vdev, vctx, "HEVC_1080p_Bal_U2_Q5",        "HEVC", 1920, 1080, 2, 5, true,  true,  4, false, 120));
                    rep.Benchmarks.Add(RunAmfCase(amfFactory, amfCtx, dev, ctx, vdev, vctx, "HEVC_1080p_Fast_U1_Q10",      "HEVC", 1920, 1080, 1, 10, true, true,  4, false, 120));
                }
            }
            catch (Exception ex)
            {
                rep.Error = ex.Message;
            }
            finally
            {
                if (amfCtx != IntPtr.Zero)
                {
                    FnAmfTerminate term = (FnAmfTerminate)Marshal.GetDelegateForFunctionPointer(Vtbl(amfCtx, 13), typeof(FnAmfTerminate));
                    term(amfCtx);
                }
                SafeAmfRelease(ref amfCtx);
                SafeRelease(ref vctx);
                SafeRelease(ref vdev);
                SafeRelease(ref ctx);
                SafeRelease(ref dev);
                SafeRelease(ref adap);
                SafeRelease(ref factory);
                if (hMod != IntPtr.Zero) FreeLibrary(hMod);
                timeEndPeriod(1);
            }
            return rep;
        }
    }
}
'@

Write-Log "Compiling built-in C# diagnostic engine..." "DarkGray"
try {
    Add-Type -TypeDefinition $csharpSource -Language CSharp -ErrorAction Stop
} catch {
    Write-Log "ERROR compiling built-in C# helper: $($_.Exception.Message)" "Red"
    Save-Report
    exit 1
}

# ------------------------------------------------------------------------------
# Helper to locate slimframes.exe
# ------------------------------------------------------------------------------
function Find-SlimFramesExe {
    if (-not [string]::IsNullOrWhiteSpace($ExePath) -and (Test-Path $ExePath)) {
        return (Resolve-Path $ExePath).Path
    }
    $running = Get-Process -Name "slimframes" -ErrorAction SilentlyContinue | Select-Object -First 1
    if ($running -and $running.Path) { return $running.Path }

    $candidates = @(
        (Join-Path (Get-Location).Path "slimframes.exe"),
        (Join-Path $PSScriptRoot "slimframes.exe"),
        (Join-Path $PSScriptRoot "target\release\slimframes.exe"),
        (Join-Path $PSScriptRoot "target\debug\slimframes.exe"),
        (Join-Path $env:LOCALAPPDATA "SlimFrames\slimframes.exe"),
        (Join-Path $env:LOCALAPPDATA "Programs\SlimFrames\slimframes.exe"),
        (Join-Path $env:ProgramFiles "SlimFrames\slimframes.exe")
    )
    foreach ($c in $candidates) {
        if ($c -and (Test-Path $c)) { return (Resolve-Path $c).Path }
    }
    return $null
}

$resolvedExe = Find-SlimFramesExe

# ------------------------------------------------------------------------------
# SECTION 1: OS, CPU, RAM, Power, Storage
# ------------------------------------------------------------------------------
Write-Section "1. SYSTEM HARDWARE, OS, POWER, AND STORAGE"

$os = Get-CimInstance Win32_OperatingSystem -ErrorAction SilentlyContinue
$ubr = Try-GetRegistryValue "HKLM:\SOFTWARE\Microsoft\Windows NT\CurrentVersion" "UBR"
$displayVer = Try-GetRegistryValue "HKLM:\SOFTWARE\Microsoft\Windows NT\CurrentVersion" "DisplayVersion"
$cpu = Get-CimInstance Win32_Processor -ErrorAction SilentlyContinue | Select-Object -First 1
$cs = Get-CimInstance Win32_ComputerSystem -ErrorAction SilentlyContinue

$ramTotalGB = if ($cs) { [math]::Round($cs.TotalPhysicalMemory / 1GB, 2) } else { 0 }
$ramFreeGB = if ($os) { [math]::Round($os.FreePhysicalMemory / 1MB, 2) } else { 0 }
$pageFileUsedMB = 0
$pageFileTotalMB = 0
$pf = Get-CimInstance Win32_PageFileUsage -ErrorAction SilentlyContinue | Select-Object -First 1
if ($pf) {
    $pageFileUsedMB = $pf.CurrentUsage
    $pageFileTotalMB = $pf.AllocatedBaseSize
}

$script:ReportData.system = [ordered]@{
    os_caption = if ($os) { $os.Caption } else { "unknown" }
    os_version = if ($os) { $os.Version } else { "unknown" }
    os_display_version = $displayVer
    os_build = if ($os) { "$($os.BuildNumber).$ubr" } else { "unknown" }
    last_boot = if ($os) { $os.LastBootUpTime.ToString("yyyy-MM-dd HH:mm:ss") } else { "unknown" }
    cpu_name = if ($cpu) { $cpu.Name.Trim() } else { "unknown" }
    cpu_cores = if ($cpu) { $cpu.NumberOfCores } else { 0 }
    cpu_threads = if ($cpu) { $cpu.NumberOfLogicalProcessors } else { 0 }
    cpu_max_mhz = if ($cpu) { $cpu.MaxClockSpeed } else { 0 }
    cpu_cur_mhz = if ($cpu) { $cpu.CurrentClockSpeed } else { 0 }
    cpu_load_pct = if ($cpu) { $cpu.LoadPercentage } else { 0 }
    ram_total_gb = $ramTotalGB
    ram_free_gb = $ramFreeGB
    pagefile_used_mb = $pageFileUsedMB
    pagefile_total_mb = $pageFileTotalMB
    slimframes_exe = $resolvedExe
}

Write-Log "  OS:            $($script:ReportData.system.os_caption) $displayVer (Build $($script:ReportData.system.os_build))"
Write-Log "  CPU:           $($script:ReportData.system.cpu_name) ($($script:ReportData.system.cpu_cores)C/$($script:ReportData.system.cpu_threads)T, cur=$($script:ReportData.system.cpu_cur_mhz)MHz / max=$($script:ReportData.system.cpu_max_mhz)MHz, load=$($script:ReportData.system.cpu_load_pct)%)"
Write-Log "  RAM:           $ramTotalGB GB total, $ramFreeGB GB free  |  Pagefile: $pageFileUsedMB / $pageFileTotalMB MB"
Write-Log "  Last Boot:     $($script:ReportData.system.last_boot)"
Write-Log "  SlimFrames:    $(if ($resolvedExe) { $resolvedExe } else { 'NOT FOUND' })"
if ($resolvedExe) {
    $exeInfo = Get-FileVersionInfoSafe $resolvedExe
    if ($exeInfo) {
        Write-Log "  Exe Version:   file=$($exeInfo.file_version) product=$($exeInfo.product_version) size=$([math]::Round($exeInfo.size_bytes/1MB,2))MB built=$($exeInfo.last_write)"
    }
}

if ($ramFreeGB -lt 2.0) {
    Add-Finding "WARN" "RAM" "Low free physical RAM during diagnostic" "$ramFreeGB GB free of $ramTotalGB GB"
}

$powerScheme = (powercfg /getactivescheme 2>$null) -join " "
$script:ReportData.power.active_scheme = $powerScheme
Write-Log "  Power Plan:    $powerScheme"
if ($powerScheme -match "Power saver") {
    Add-Finding "WARN" "POWER" "Windows is on Power Saver plan, which throttles CPU clocks" $powerScheme
}

# Storage info
try {
    $disks = Get-PhysicalDisk -ErrorAction SilentlyContinue | ForEach-Object {
        [ordered]@{
            friendly_name = $_.FriendlyName
            media_type = "$($_.MediaType)"
            bus_type = "$($_.BusType)"
            size_gb = [math]::Round($_.Size / 1GB, 1)
            health = "$($_.HealthStatus)"
        }
    }
    $vols = Get-Volume -ErrorAction SilentlyContinue | Where-Object { $_.DriveLetter } | ForEach-Object {
        [ordered]@{
            drive = "$($_.DriveLetter):"
            fs = $_.FileSystem
            free_gb = [math]::Round($_.SizeRemaining / 1GB, 1)
            size_gb = [math]::Round($_.Size / 1GB, 1)
        }
    }
    $script:ReportData.storage = @($disks)
    foreach ($d in $disks) {
        Write-Log "  Disk:          $($d.friendly_name) | $($d.media_type) ($($d.bus_type)) | $($d.size_gb) GB | $($d.health)"
    }
    foreach ($v in $vols) {
        Write-Log "  Volume:        $($v.drive) ($($v.fs)) $($v.free_gb) / $($v.size_gb) GB free"
    }
} catch {}

# ------------------------------------------------------------------------------
# SECTION 2: GPUs, Drivers, AMF Runtime Files, and DXGI Topology
# ------------------------------------------------------------------------------
Write-Section "2. GPUs, DRIVERS, DISPLAYS, AND DXGI TOPOLOGY"

$gpus = Get-CimInstance Win32_VideoController -ErrorAction SilentlyContinue
$gpuList = @()
foreach ($g in $gpus) {
    $vramMB = [math]::Round(($g.AdapterRAM) / 1MB, 0)
    $drvDate = if ($g.DriverDate) { $g.DriverDate.ToString("yyyy-MM-dd") } else { "unknown" }
    $entry = [ordered]@{
        name = $g.Name
        pnp_id = $g.PNPDeviceID
        driver_version = $g.DriverVersion
        driver_date = $drvDate
        status = $g.Status
        cur_mode = "$($g.CurrentHorizontalResolution)x$($g.CurrentVerticalResolution) @ $($g.CurrentRefreshRate)Hz"
        adapter_ram_wmi_mb = $vramMB
    }
    $gpuList += $entry
    Write-Log "  GPU (WMI):     $($g.Name) | Driver $($g.DriverVersion) ($drvDate) | Status=$($g.Status) | $($entry.cur_mode)"
    Write-Log "                 PNP: $($g.PNPDeviceID)"
    if ($g.Name -match "RX 580|RX 570|RX 590|RX 480|RX 470|Radeon RX 5") {
        Add-Finding "INFO" "GPU" "AMD Polaris GPU detected (VCE 3.4 hardware encoder)" "$($g.Name), driver $($g.DriverVersion) ($drvDate)"
    }
}
$script:ReportData.gpus = $gpuList

# Check AMD driver / AMF runtime DLLs in System32
$dllNames = @(
    "amfrt64.dll",
    "amf-mft-h264-decoder64.dll",
    "amf-component-vce64.dll",
    "amf-component-uvd64.dll",
    "amf-mft-h264-encoder64.dll",
    "amf-mft-hevc-encoder64.dll",
    "amdh264enc64.dll",
    "amdh265enc64.dll",
    "amdenc64.dll",
    "atiadlxx.dll",
    "aticfx64.dll",
    "atio6axx.dll",
    "amdvlk64.dll"
)
$dllInfos = @()
foreach ($dn in $dllNames) {
    $full = Join-Path $env:SystemRoot "System32\$dn"
    $info = Get-FileVersionInfoSafe $full
    if ($info) {
        $dllInfos += $info
        Write-Log "  Driver DLL:    $dn | ver=$($info.file_version) | date=$($info.last_write) | $([math]::Round($info.size_bytes/1KB,0)) KB"
    }
}
# Also search DriverStore for amfrt64.dll / amdh264enc64.dll in case multiple driver versions exist
$dsMatches = Get-ChildItem -Path (Join-Path $env:SystemRoot "System32\DriverStore\FileRepository") -Filter "amfrt64.dll" -Recurse -ErrorAction SilentlyContinue
if ($dsMatches) {
    foreach ($m in $dsMatches) {
        $vi = $m.VersionInfo
        Write-Log "  DriverStore:   amfrt64.dll | ver=$($vi.FileVersion) | $($m.Directory.Name)"
    }
}
$script:ReportData.driver_files = $dllInfos

# DXGI Adapter & Output enumeration
$dxgiAdapters = [SlimFramesDiag.NativeProbe]::EnumerateDxgi()
$script:ReportData.dxgi_adapters = $dxgiAdapters
foreach ($a in $dxgiAdapters) {
    Write-Log ("  DXGI[{0}]:       {1} | VEN={2} DEV={3} | VRAM={4:F0}MB Shared={5:F0}MB | LUID={6} | SW={7}" -f `
        $a.Index, $a.Description, $a.VendorIdHex, $a.DeviceIdHex, $a.DedicatedVramMB, $a.SharedSysMemMB, $a.LuidHex, $a.IsSoftware)
    foreach ($o in $a.Outputs) {
        $rotStr = switch ($o.Rotation) { 1 { "0deg" } 2 { "90deg" } 3 { "180deg" } 4 { "270deg" } default { "Unspecified" } }
        Write-Log "    Output:      $($o.DeviceName) | $($o.Width)x$($o.Height) at ($($o.Left),$($o.Top)) | Attached=$($o.Attached) | Rotation=$rotStr"
        if ($o.Rotation -ne 1 -and $o.Rotation -ne 0) {
            Add-Finding "WARN" "DISPLAY" "Monitor is rotated, which disables DXGI Desktop Duplication" "$($o.DeviceName) rotation=$rotStr"
        }
    }
}

# Exact monitor refresh rates via EnumDisplaySettingsW
Add-Type -TypeDefinition @"
using System;
using System.Collections.Generic;
using System.Runtime.InteropServices;

public static class DisplayQuery {
    [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)]
    public struct DEVMODEW {
        [MarshalAs(UnmanagedType.ByValTStr, SizeConst = 32)] public string dmDeviceName;
        public ushort dmSpecVersion;
        public ushort dmDriverVersion;
        public ushort dmSize;
        public ushort dmDriverExtra;
        public uint dmFields;
        public int dmPositionX;
        public int dmPositionY;
        public uint dmDisplayOrientation;
        public uint dmDisplayFixedOutput;
        public short dmColor;
        public short dmDuplex;
        public short dmYResolution;
        public short dmTTOption;
        public short dmCollate;
        [MarshalAs(UnmanagedType.ByValTStr, SizeConst = 32)] public string dmFormName;
        public ushort dmLogPixels;
        public uint dmBitsPerPel;
        public uint dmPelsWidth;
        public uint dmPelsHeight;
        public uint dmDisplayFlags;
        public uint dmDisplayFrequency;
        public uint dmICMMethod;
        public uint dmICMIntent;
        public uint dmMediaType;
        public uint dmDitherType;
        public uint dmReserved1;
        public uint dmReserved2;
        public uint dmPanningWidth;
        public uint dmPanningHeight;
    }

    [DllImport("user32.dll", CharSet = CharSet.Unicode)]
    public static extern bool EnumDisplaySettingsW(string deviceName, int modeNum, ref DEVMODEW dm);

    public static string GetMode(string deviceName) {
        DEVMODEW dm = new DEVMODEW();
        dm.dmSize = (ushort)Marshal.SizeOf(typeof(DEVMODEW));
        if (!EnumDisplaySettingsW(deviceName, -1, ref dm)) return "unknown";
        return string.Format("{0}x{1}@{2}Hz pos=({3},{4}) bpp={5} orient={6}", dm.dmPelsWidth, dm.dmPelsHeight, dm.dmDisplayFrequency, dm.dmPositionX, dm.dmPositionY, dm.dmBitsPerPel, dm.dmDisplayOrientation);
    }
}
"@ -Language CSharp

$refreshList = @()
foreach ($a in $dxgiAdapters) {
    foreach ($o in $a.Outputs) {
        $modeStr = [DisplayQuery]::GetMode($o.DeviceName)
        Write-Log "    Win32 Mode:  $($o.DeviceName) -> $modeStr"
        if ($modeStr -match "@(\d+)Hz") { $refreshList += [int]$matches[1] }
        $script:ReportData.displays += [ordered]@{ device = $o.DeviceName; mode = $modeStr; width = $o.Width; height = $o.Height; rotation = $o.Rotation }
    }
}
$uniqHz = @($refreshList | Sort-Object -Unique)
if ($uniqHz.Count -gt 1) {
    Add-Finding "WARN" "DISPLAY" "Mixed refresh-rate multi-monitor setup detected (can cause DWM/DXGI pacing jitter)" ("Refresh rates: " + ($uniqHz -join "Hz, ") + "Hz")
}
foreach ($hz in $uniqHz) {
    if ($hz -eq 59 -or $hz -eq 119 -or $hz -eq 143 -or $hz -eq 164 -or $hz -eq 239) {
        Add-Finding "WARN" "DISPLAY" "Fractional refresh rate detected ($hz Hz = $([math]::Round($hz + 0.94, 2))Hz style)" "Can cause periodic frame beat drops when capturing at exact integer 60 FPS"
    }
}

# ------------------------------------------------------------------------------
# SECTION 3: Windows Graphics, DWM, Game Mode, AMD Driver Registry Flags
# ------------------------------------------------------------------------------
Write-Section "3. WINDOWS GRAPHICS, DWM, GAME BAR, AND AMD REGISTRY FLAGS"

$hags = Try-GetRegistryValue "HKLM:\SYSTEM\CurrentControlSet\Control\GraphicsDrivers" "HwSchMode"
$tdrDelay = Try-GetRegistryValue "HKLM:\SYSTEM\CurrentControlSet\Control\GraphicsDrivers" "TdrDelay"
$mpo = Try-GetRegistryValue "HKLM:\SOFTWARE\Microsoft\Windows\Dwm" "OverlayTestMode"
$gameMode = Try-GetRegistryValue "HKCU:\Software\Microsoft\GameBar" "AutoGameModeEnabled"
$appCap = Try-GetRegistryValue "HKCU:\Software\Microsoft\Windows\CurrentVersion\GameDVR" "AppCaptureEnabled"
$histCap = Try-GetRegistryValue "HKCU:\System\GameConfigStore" "GameDVR_Enabled"
$fseMode = Try-GetRegistryValue "HKCU:\System\GameConfigStore" "GameDVR_FSEBehaviorMode"
$dxGlobal = Try-GetRegistryValue "HKCU:\Software\Microsoft\DirectX\UserGpuPreferences" "DirectXUserGlobalSettings"

$script:ReportData.graphics_flags = [ordered]@{
    hags_hwschmode = $hags
    tdr_delay = $tdrDelay
    dwm_overlay_test_mode = $mpo
    game_mode = $gameMode
    gamedvr_app_capture = $appCap
    gamedvr_enabled = $histCap
    gamedvr_fse_mode = $fseMode
    dx_user_global_settings = $dxGlobal
}

Write-Log "  HAGS (HwSchMode):          $(if ($null -eq $hags) { 'default (unset)' } elseif ($hags -eq 2) { 'ON (2)' } else { "OFF ($hags)" })"
Write-Log "  DWM MPO (OverlayTestMode): $(if ($null -eq $mpo) { 'ENABLED (default)' } elseif ($mpo -eq 5) { 'DISABLED (5)' } else { $mpo })"
Write-Log "  TdrDelay:                  $(if ($null -eq $tdrDelay) { 'default (2s)' } else { "$tdrDelay s" })"
Write-Log "  Game Mode:                 $(if ($null -eq $gameMode) { 'default (ON)' } else { $gameMode })"
Write-Log "  GameDVR AppCaptureEnabled: $(if ($null -eq $appCap) { 'default' } else { $appCap })"
Write-Log "  GameDVR_Enabled:           $(if ($null -eq $histCap) { 'default' } else { $histCap })"
Write-Log "  GameDVR_FSEBehaviorMode:   $(if ($null -eq $fseMode) { 'default' } else { $fseMode })"
Write-Log "  DX UserGlobalSettings:     $(if ($null -eq $dxGlobal) { 'default' } else { $dxGlobal })"

if ($hags -eq 2) {
    Add-Finding "INFO" "GRAPHICS" "Hardware-Accelerated GPU Scheduling (HAGS) is ON" "HwSchMode=2"
}
if ($appCap -eq 1 -or $histCap -eq 1) {
    Add-Finding "WARN" "GAMEDVR" "Windows Game Bar / Background Recording is enabled and can contend for the GPU encoder" "AppCaptureEnabled=$appCap GameDVR_Enabled=$histCap"
}

# ------------------------------------------------------------------------------
# SECTION 4: Running Processes, Overlays, Recorders, Anti-Cheat Services
# ------------------------------------------------------------------------------
Write-Section "4. COMPETING PROCESSES, OVERLAYS, RECORDERS, AND ANTI-CHEAT"

$interestingProcs = @(
    "slimframes", "obs64", "obs32", "streamlabs", "AMDRSServ", "RadeonSoftware", "AMDRSSrcExt",
    "amdow", "cncmd", "NVIDIA Overlay", "nvcontainer", "Discord", "steam", "steamwebhelper",
    "GameOverlayUI", "RTSS", "MSIAfterburner", "Overwolf", "GameBar", "GameBarFTServer",
    "Medal", "MedalEncoder", "Outplayed", "wallpaper32", "wallpaper64", "lively",
    "LosslessScaling", "ShareX", "SteelSeriesGG", "javaw", "java", "dwm", "explorer"
)

$foundProcs = @()
foreach ($pName in $interestingProcs) {
    $ps = Get-Process -Name $pName -ErrorAction SilentlyContinue
    foreach ($p in $ps) {
        $prio = try { "$($p.PriorityClass)" } catch { "n/a" }
        $wsMB = [math]::Round($p.WorkingSet64 / 1MB, 1)
        $cpuS = try { [math]::Round($p.CPU, 1) } catch { 0 }
        $foundProcs += [ordered]@{ name = $p.ProcessName; pid = $p.Id; priority = $prio; ram_mb = $wsMB; cpu_s = $cpuS; threads = $p.Threads.Count }
        Write-Log ("  Proc:          {0,-20} PID={1,-7} Prio={2,-12} RAM={3,7:F1}MB CPU={4,8:F1}s Threads={5}" -f $p.ProcessName, $p.Id, $prio, $wsMB, $cpuS, $p.Threads.Count)
    }
}
$script:ReportData.processes.relevant = $foundProcs

# Warn on competing recorders/overlays
$procNamesRunning = @($foundProcs | ForEach-Object { $_.name.ToLowerInvariant() })
if ($procNamesRunning -contains "amdrsserv" -or $procNamesRunning -contains "amdow") {
    Add-Finding "WARN" "CONFLICT" "AMD Radeon Software / ReLive service is running (can conflict with AMF sessions or overlays)" "AMDRSServ/amdow active"
}
if ($procNamesRunning -contains "obs64" -or $procNamesRunning -contains "obs32" -or $procNamesRunning -contains "medalencoder" -or $procNamesRunning -contains "streamlabs") {
    Add-Finding "WARN" "CONFLICT" "Another screen recorder is currently running and competing for the hardware encoder"
}
if ($procNamesRunning -contains "rtss" -or $procNamesRunning -contains "msiafterburner") {
    Add-Finding "INFO" "OVERLAY" "RTSS / MSI Afterburner running (can interact with game capture hooks)"
}
if ($procNamesRunning -contains "wallpaper32" -or $procNamesRunning -contains "wallpaper64" -or $procNamesRunning -contains "lively") {
    Add-Finding "INFO" "OVERLAY" "Animated wallpaper app running (adds constant DWM/GPU frames)"
}

# Top 8 CPU consumers right now
Write-Log "  --- Top CPU-time processes ---"
$topProcs = @()
foreach ($p in (Get-Process -ErrorAction SilentlyContinue)) {
    try {
        $cpuVal = [double]$p.CPU
        $wsVal = [math]::Round($p.WorkingSet64 / 1MB, 1)
        $topProcs += [pscustomobject]@{ Name = $p.ProcessName; Id = $p.Id; RamMB = $wsVal; CpuS = [math]::Round($cpuVal, 1) }
    } catch {}
}
$topProcs | Sort-Object CpuS -Descending | Select-Object -First 8 | ForEach-Object {
    Write-Log ("  TopProc:       {0,-24} PID={1,-7} RAM={2,7:F1}MB CPU={3,8:F1}s" -f $_.Name, $_.Id, $_.RamMB, $_.CpuS)
}

# Anti-cheat services
$acServices = @("EasyAntiCheat", "EasyAntiCheat_EOS", "BEService", "vgc", "vgk")
foreach ($sn in $acServices) {
    $svc = Get-Service -Name $sn -ErrorAction SilentlyContinue
    if ($svc) {
        Write-Log "  Service:       $sn -> $($svc.Status) ($($svc.StartType))"
        $script:ReportData.services += [ordered]@{ name = $sn; status = "$($svc.Status)"; start_type = "$($svc.StartType)" }
        if ($svc.Status -eq "Running" -and ($sn -eq "EasyAntiCheat" -or $sn -eq "EasyAntiCheat_EOS" -or $sn -eq "BEService")) {
            Add-Finding "INFO" "HOOK" "Anti-cheat service running ($sn) which disables SlimFrames game capture hooks"
        }
    }
}

# ------------------------------------------------------------------------------
# SECTION 5: SlimFrames Config & Hook DLL Cache
# ------------------------------------------------------------------------------
Write-Section "5. SLIMFRAMES CONFIGURATION AND HOOK CACHE"

$configCandidates = @()
if ($resolvedExe) {
    $exeDir = Split-Path $resolvedExe -Parent
    $configCandidates += (Join-Path $exeDir "settings.json")
}
if ($env:APPDATA) {
    $configCandidates += (Join-Path $env:APPDATA "slimframes\settings.json")
}
$configCandidates = @($configCandidates | Select-Object -Unique)

$activeConfigObj = $null
$detectedOutputDirs = @()

foreach ($cp in $configCandidates) {
    if (Test-Path $cp) {
        $raw = Get-Content $cp -Raw -ErrorAction SilentlyContinue
        Write-Log "  Config found:  $cp" "White"
        foreach ($line in ($raw -split "`r?`n")) {
            Write-Log "    $line"
        }
        $entry = [ordered]@{ path = $cp; raw = (Sanitize-Text $raw); parsed = $null }
        try {
            $cleanJson = [regex]::Replace($raw.TrimStart([char]0xFEFF), '(?m)//.*$', '')
            $parsed = $cleanJson | ConvertFrom-Json
            $entry.parsed = $parsed
            if ($null -eq $activeConfigObj) { $activeConfigObj = $parsed }
            if ($parsed.PSObject.Properties["output_dir"] -and $parsed.output_dir -and (Test-Path $parsed.output_dir)) {
                $detectedOutputDirs += $parsed.output_dir
            }
        } catch {
            Add-Finding "WARN" "CONFIG" "Could not parse settings.json cleanly" "$cp ($($_.Exception.Message))"
        }
        $script:ReportData.configs += $entry
    } else {
        Write-Log "  Config absent: $cp" "DarkGray"
    }
}

if ($activeConfigObj) {
    $getCfg = {
        param([string]$k)
        if ($activeConfigObj.PSObject.Properties[$k]) { return $activeConfigObj.$k }
        return $null
    }
    $cfgPreset = & $getCfg "encoder_preset"
    $cfgFps = & $getCfg "fps"
    $cfgRes = & $getCfg "resolution"
    $cfgCodec = & $getCfg "codec"
    $cfgCursor = & $getCfg "cursor"
    $cfgGamePrio = & $getCfg "game_priority"
    $cfgCfr = & $getCfg "cfr"

    if ($cfgPreset -eq "quality") {
        Add-Finding "WARN" "CONFIG" "encoder_preset is 'quality' which can exceed AMD RX 580 VCE 3.4 real-time throughput at 1080p60" "encoder_preset=quality"
    }
    if ($null -ne $cfgFps -and [int]$cfgFps -gt 60) {
        Add-Finding "WARN" "CONFIG" "fps is above 60 ($cfgFps) which often overloads RX 580 VCE 3.4 at 1080p" "fps=$cfgFps"
    }
    if ($cfgRes -eq "P1440" -or $cfgRes -eq "Native") {
        Add-Finding "INFO" "CONFIG" "resolution is $cfgRes (higher GPU conversion and encoder load)"
    }
    if ($cfgCodec -eq "AV1") {
        Add-Finding "WARN" "CONFIG" "codec is AV1, not supported by RX 580 (will fall back to H.264)"
    }
    if ($cfgCursor -eq $true) {
        Add-Finding "INFO" "CONFIG" "cursor=true disables SlimFrames zero-copy convert_direct path (forces extra CopyResource + CursorOverlay + VideoProcessorBlt pass every frame)"
    }
    if ($cfgGamePrio -eq $true) {
        Add-Finding "INFO" "CONFIG" "game_priority=true keeps SlimFrames capture/encode threads and GPU device at normal priority (can starve capture when GPU hits 99%)"
    }
    if ($cfgCfr -eq $false) {
        Add-Finding "INFO" "CONFIG" "cfr=false (VFR mode) writes variable per-frame durations into MP4 stts"
    }
}

$hookDir = Join-Path $env:LOCALAPPDATA "slimframes\hook"
if (Test-Path $hookDir) {
    Get-ChildItem $hookDir -ErrorAction SilentlyContinue | ForEach-Object {
        Write-Log "  Hook DLL:      $($_.Name) | $([math]::Round($_.Length/1KB,1)) KB | $($_.LastWriteTime.ToString('yyyy-MM-dd HH:mm:ss'))"
        $script:ReportData.hook_cache += [ordered]@{ name = $_.Name; size = $_.Length; modified = $_.LastWriteTime.ToString("yyyy-MM-dd HH:mm:ss") }
    }
}

# ------------------------------------------------------------------------------
# SECTION 6: Windows Timer Resolution & Sleep Overshoot
# ------------------------------------------------------------------------------
Write-Section "6. WINDOWS TIMER RESOLUTION AND SLEEP OVERSHOOT"

$timerRep = [SlimFramesDiag.TimerProbe]::Run()
$script:ReportData.timer = $timerRep
Write-Log ("  System Timer:  min={0:F3}ms  max={1:F3}ms  current_before={2:F3}ms  current_with_1ms_period={3:F3}ms  beginPeriodOk={4}" -f `
    $timerRep.MinResMs, $timerRep.MaxResMs, $timerRep.CurrentResBeforeMs, $timerRep.CurrentResDuringMs, $timerRep.BeginPeriodOk)
Write-Log ("  Sleep(1ms)  before timeBeginPeriod(1): min={0:F2}ms avg={1:F2}ms p50={2:F2}ms p95={3:F2}ms max={4:F2}ms" -f `
    $timerRep.Sleep1Before.MinMs, $timerRep.Sleep1Before.AvgMs, $timerRep.Sleep1Before.P50Ms, $timerRep.Sleep1Before.P95Ms, $timerRep.Sleep1Before.MaxMs)
Write-Log ("  Sleep(1ms)  during timeBeginPeriod(1): min={0:F2}ms avg={1:F2}ms p50={2:F2}ms p95={3:F2}ms max={4:F2}ms" -f `
    $timerRep.Sleep1During.MinMs, $timerRep.Sleep1During.AvgMs, $timerRep.Sleep1During.P50Ms, $timerRep.Sleep1During.P95Ms, $timerRep.Sleep1During.MaxMs)
Write-Log ("  Sleep(16ms) during timeBeginPeriod(1): min={0:F2}ms avg={1:F2}ms p50={2:F2}ms p95={3:F2}ms max={4:F2}ms" -f `
    $timerRep.Sleep16During.MinMs, $timerRep.Sleep16During.AvgMs, $timerRep.Sleep16During.P50Ms, $timerRep.Sleep16During.P95Ms, $timerRep.Sleep16During.MaxMs)

if ($timerRep.Sleep1During.P95Ms -gt 3.0) {
    Add-Finding "WARN" "TIMER" "Sleep(1ms) p95 overshoot is high even with timeBeginPeriod(1)" ("p95={0:F2}ms max={1:F2}ms" -f $timerRep.Sleep1During.P95Ms, $timerRep.Sleep1During.MaxMs)
}
if ($timerRep.Sleep16During.P95Ms -gt 17.8) {
    Add-Finding "WARN" "TIMER" "Sleep(16ms) frequently overshoots a 60Hz frame interval (16.67ms)" ("p95={0:F2}ms max={1:F2}ms" -f $timerRep.Sleep16During.P95Ms, $timerRep.Sleep16During.MaxMs)
} else {
    Add-Finding "OK" "TIMER" "Timer resolution and Sleep(16ms) pacing look healthy" ("p95={0:F2}ms" -f $timerRep.Sleep16During.P95Ms)
}

# ------------------------------------------------------------------------------
# Helper to print an MP4 frame-timing report
# ------------------------------------------------------------------------------
function Print-Mp4Report($rep, [string]$label) {
    Write-Log ""
    Write-Log "  --- MP4 Analysis: $label ---" "White"
    Write-Log "  File:          $($rep.Path) ($([math]::Round($rep.FileSizeBytes / 1MB, 2)) MB)"
    if ($rep.Error) {
        Write-Log "  ERROR:         $($rep.Error)" "Red"
        return
    }
    Write-Log ("  Stream:        {0} {1}x{2} | {3} frames | {4:F2}s | {5:F2} FPS avg (nominal {6:F2}) | {7:F2} Mbps | Fragmented={8}" -f `
        $rep.VideoCodec, $rep.Width, $rep.Height, $rep.TotalFrames, $rep.VideoDurationSec, $rep.AvgFps, $rep.NominalFps, $rep.VideoBitrateMbps, $rep.Fragmented)
    Write-Log ("  GOP/B-frames:  keyframes={0} minGOP={1:F2}s maxGOP={2:F2}s | ctts={3} (nonzero={4}) | avgKey={5}B avgP={6}B max={7}B" -f `
        $rep.KeyframeCount, $rep.MinGopSec, $rep.MaxGopSec, $rep.HasCtts, $rep.NonZeroCttsCount, $rep.AvgKeyBytes, $rep.AvgDeltaBytes, $rep.MaxFrameBytes)
    if ($rep.AudioTrackCount -gt 0) {
        Write-Log ("  Audio:         tracks={0} dur={1:F2}s | A/V drift={2:F1}ms" -f $rep.AudioTrackCount, $rep.AudioDurationSec, $rep.AvDriftMs)
    }
    Write-Log ("  Frame Deltas:  min={0:F2}  p1={1:F2}  p5={2:F2}  p25={3:F2}  p50={4:F2}  mean={5:F2}  p75={6:F2}  p95={7:F2}  p99={8:F2}  p99.9={9:F2}  max={10:F2} ms" -f `
        $rep.MinDeltaMs, $rep.P1DeltaMs, $rep.P5DeltaMs, $rep.P25DeltaMs, $rep.P50DeltaMs, $rep.MeanDeltaMs, $rep.P75DeltaMs, $rep.P95DeltaMs, $rep.P99DeltaMs, $rep.P999DeltaMs, $rep.MaxDeltaMs)
    Write-Log ("  Smoothness:    score={0:F1}/100 | stddev={1:F2}ms | jitter={2:F2}ms | 1%low={3:F1}fps | 0.1%low={4:F1}fps" -f `
        $rep.SmoothnessScore, $rep.StdDevMs, $rep.MeanAbsJitterMs, $rep.OnePercentLowFps, $rep.PointOnePercentLowFps)
    Write-Log ("  Anomalies:     <1ms={0}  <5ms={1}  >1.5x={2}  >2x={3}  >3x={4}  onKey={5}  nearKey={6}  pattern={7}" -f `
        $rep.TinyUnder1Ms, $rep.MicroUnder5Ms, $rep.DropsOver1_5x, $rep.DropsOver2x, $rep.DropsOver3x, $rep.SpikesOnKeyframe, $rep.SpikesNearKeyframe, $rep.BeatPatternHint)
    Write-Log ("  Histogram ms:  <1:{0}  1-8:{1}  8-14:{2}  14-18:{3}  18-25:{4}  25-35:{5}  35-55:{6}  55-100:{7}  100-250:{8}  >250:{9}" -f `
        $rep.HistLt1, $rep.Hist1To8, $rep.Hist8To14, $rep.Hist14To18, $rep.Hist18To25, $rep.Hist25To35, $rep.Hist35To55, $rep.Hist55To100, $rep.Hist100To250, $rep.HistGt250)
    if ($rep.First20DeltasMs) {
        Write-Log ("  First 20 ms:   " + (($rep.First20DeltasMs | ForEach-Object { "{0:F1}" -f $_ }) -join ", "))
    }
    if ($rep.Worst20Spikes -and $rep.Worst20Spikes.Length -gt 0) {
        $topStr = ($rep.Worst20Spikes | Select-Object -First 10 | ForEach-Object {
            "f{0}@{1:F2}s={2:F1}ms({3:F1}x,{4}B{5})" -f $_.Index, $_.TimeSec, $_.DeltaMs, $_.RatioToMedian, $_.SizeBytes, $(if ($_.IsKey) { ",K" } else { "" })
        }) -join "  "
        Write-Log "  Worst 10:      $topStr"
    }
}

# ------------------------------------------------------------------------------
# SECTION 7: Analyze User's Existing Recordings (MP4 Deep Frame-Timing)
# ------------------------------------------------------------------------------
Write-Section "7. EXISTING RECORDINGS MP4 FRAME-TIMING ANALYSIS"

$mp4Targets = New-Object System.Collections.Generic.List[string]
foreach ($mp in $Mp4Path) {
    if ($mp -and (Test-Path $mp)) { $mp4Targets.Add((Resolve-Path $mp).Path) }
}
if ($mp4Targets.Count -eq 0) {
    $searchDirs = @($detectedOutputDirs)
    if ($searchDirs.Count -eq 0) {
        $vidDir = [Environment]::GetFolderPath("MyVideos")
        if ($vidDir -and (Test-Path $vidDir)) { $searchDirs += $vidDir }
    }
    foreach ($sd in ($searchDirs | Select-Object -Unique)) {
        Get-ChildItem -Path $sd -Filter "*.mp4" -ErrorAction SilentlyContinue |
            Sort-Object LastWriteTime -Descending |
            Select-Object -First 5 |
            ForEach-Object { $mp4Targets.Add($_.FullName) }
    }
}

if ($mp4Targets.Count -eq 0) {
    Write-Log "  No existing .mp4 files found to analyze. Pass -Mp4Path <file.mp4> to analyze a specific stuttery recording." "DarkGray"
} else {
    $idx = 0
    foreach ($mp in $mp4Targets) {
        $idx++
        $csvFile = Join-Path $csvDir ("existing-{0}-{1}.csv" -f $idx, ([System.IO.Path]::GetFileNameWithoutExtension($mp) -replace '[^a-zA-Z0-9_-]', '_'))
        $rep = [SlimFramesDiag.Mp4Analyzer]::Analyze($mp, $csvFile)
        $script:ReportData.existing_mp4s += $rep
        Print-Mp4Report $rep "existing #$idx"
        if (-not $rep.Error -and $rep.TotalFrames -gt 0) {
            if ($rep.DropsOver2x -gt 0) {
                Add-Finding "WARN" "EXISTING_MP4" "Existing recording has $($rep.DropsOver2x) severe frame gaps (>2x median)" ("{0} | max={1:F1}ms | score={2:F1}" -f ([System.IO.Path]::GetFileName($mp)), $rep.MaxDeltaMs, $rep.SmoothnessScore)
            }
            if ($rep.TinyUnder1Ms -gt 2) {
                Add-Finding "WARN" "EXISTING_MP4" "Existing recording has $($rep.TinyUnder1Ms) tiny clamped frames (<1ms)" "Indicates bursty delivery or PTS collision"
            }
            if ($rep.BeatPatternHint -match "^PERIODIC") {
                Add-Finding "WARN" "EXISTING_MP4" "Existing recording shows periodic frame-drop beat pattern" $rep.BeatPatternHint
            }
            if ($rep.SpikesOnKeyframe -ge 3 -and $rep.DropsOver1_5x -gt 0 -and ($rep.SpikesOnKeyframe / $rep.DropsOver1_5x) -gt 0.4) {
                Add-Finding "WARN" "EXISTING_MP4" "Frame spikes correlate strongly with keyframes ($($rep.SpikesOnKeyframe)/$($rep.DropsOver1_5x))" "Likely encoder bitrate/IDR spike or VCE stall"
            }
            if ($rep.Fragmented) {
                Add-Finding "WARN" "EXISTING_MP4" "Recording file is still fragmented (moof present, unfinalized)" ([System.IO.Path]::GetFileName($mp))
            }
        }
    }
}

# ------------------------------------------------------------------------------
# SECTION 8: Direct AMD AMF Hardware Encoder Benchmark (Zero Capture Overhead)
# ------------------------------------------------------------------------------
if (-not $SkipBenchmarks) {
    Write-Section "8. DIRECT AMD AMF HARDWARE ENCODER BENCHMARK (ZERO CAPTURE OVERHEAD)"
    Write-Log "  Probing amfrt64.dll and running isolated 120-frame encode matrix on AMD GPU..." "DarkGray"
    $amfRep = [SlimFramesDiag.NativeProbe]::ProbeAmf([bool]$IncludeHevc)
    $script:ReportData.amf_probe = $amfRep
    Write-Log "  AMD Adapter Found: $($amfRep.AmdAdapterFound) ($($amfRep.AdapterName))"
    Write-Log "  amfrt64.dll Loaded: $($amfRep.DllLoaded)  |  Version: $($amfRep.AmfVersionParsed) ($($amfRep.AmfVersionHex))"
    if ($amfRep.DllError) { Write-Log "  DLL Error:         $($amfRep.DllError)" "Red" }
    if ($amfRep.Error) { Write-Log "  AMF Error:         $($amfRep.Error)" "Red" }
    if ($amfRep.AmdAdapterFound) {
        Write-Log "  Components:        H264=$($amfRep.H264ComponentOk)  HEVC=$($amfRep.HevcComponentOk)  AV1=$($amfRep.Av1ComponentOk)  VideoProcessor=$($amfRep.VideoProcessorOk)"
        if (-not $amfRep.DllLoaded) {
            Add-Finding "CRITICAL" "AMF" "amfrt64.dll failed to load on AMD GPU (SlimFrames falls back to Media Foundation)" $amfRep.DllError
        } elseif (-not $amfRep.H264ComponentOk) {
            Add-Finding "CRITICAL" "AMF" "AMD AMF H.264 component unavailable or GetCaps failed"
        }
        if ($amfRep.Benchmarks -and $amfRep.Benchmarks.Count -gt 0) {
            Write-Log ""
            Write-Log ("  {0,-26} {1,6} {2,6} {3,6} {4,7} {5,7} {6,7} {7,7} {8,5} {9,5} {10,6} {11,6}" -f `
                "Case", "FPS", "Conv", "Wrap", "SubAvg", "SubMax", "LatAvg", "LatMax", "Full", "PtsE", "Wall95", "Mbps") "White"
            Write-Log ("  " + ("-" * 108)) "DarkGray"
            foreach ($b in $amfRep.Benchmarks) {
                if (-not $b.Ok) {
                    Write-Log ("  {0,-26} FAILED: {1}" -f $b.Label, $b.Error) "Red"
                    Add-Finding "WARN" "AMF_BENCH" "AMF case $($b.Label) failed" $b.Error
                    continue
                }
                Write-Log ("  {0,-26} {1,6:F1} {2,6:F2} {3,6:F2} {4,7:F2} {5,7:F2} {6,7:F2} {7,7:F2} {8,5} {9,5} {10,6:F2} {11,6:F1}" -f `
                    $b.Label, $b.EffectiveFps, $b.ConvertAvgMs, $b.WrapAvgMs, $b.SubmitAvgMs, $b.SubmitMaxMs, `
                    $b.LatencyAvgMs, $b.LatencyMaxMs, $b.InputFullCount, ($b.PtsMismatchCount + $b.PtsReorderedCount), $b.WallP95Ms, $b.OutputMbps)
                if ($b.PtsMismatchCount -gt 0 -or $b.PtsReorderedCount -gt 0) {
                    Add-Finding "CRITICAL" "AMF_PTS" "AMF did not preserve input PTS in $($b.Label)" "mismatch=$($b.PtsMismatchCount) reordered=$($b.PtsReorderedCount)"
                }
                if ($b.Label -eq "H264_1080p_Bal_U2_Q0_DEF" -and $b.EffectiveFps -lt 58.0) {
                    Add-Finding "CRITICAL" "AMF_SPEED" "Default AMF 1080p Balanced cannot sustain 60 FPS even with zero capture overhead" ("{0:F1} FPS, wall_p95={1:F2}ms" -f $b.EffectiveFps, $b.WallP95Ms)
                }
                if ($b.Label -eq "H264_1080p_Qual_U2_Q2" -and $b.EffectiveFps -lt 58.0) {
                    Add-Finding "WARN" "AMF_SPEED" "AMF 1080p Quality preset cannot sustain 60 FPS" ("{0:F1} FPS, wall_p95={1:F2}ms" -f $b.EffectiveFps, $b.WallP95Ms)
                }
                if ($b.LatencyMaxMs -gt 80.0) {
                    Add-Finding "WARN" "AMF_LATENCY" "AMF encode latency spike in $($b.Label)" ("lat_max={0:F2}ms lat_avg={1:F2}ms" -f $b.LatencyMaxMs, $b.LatencyAvgMs)
                }
            }
            $defRow = $amfRep.Benchmarks | Where-Object { $_.Label -eq "H264_1080p_Bal_U2_Q0_DEF" -and $_.Ok } | Select-Object -First 1
            $fastRow = $amfRep.Benchmarks | Where-Object { $_.Label -eq "H264_1080p_Fast_U1_Q1" -and $_.Ok } | Select-Object -First 1
            if ($defRow -and $fastRow -and $fastRow.EffectiveFps -gt ($defRow.EffectiveFps * 1.25)) {
                Add-Finding "WARN" "AMF_PRESET" "AMF Fast preset is significantly faster than default Balanced" ("Fast={0:F1} FPS vs Bal={1:F1} FPS" -f $fastRow.EffectiveFps, $defRow.EffectiveFps)
            }
        }
    }
}

# ------------------------------------------------------------------------------
# SECTION 9: Direct DXGI Desktop Duplication Pacing Probe
# ------------------------------------------------------------------------------
if (-not $SkipDuplication) {
    Write-Section "9. DIRECT DXGI DESKTOP DUPLICATION PACING PROBE (${DupSeconds}s)"
    Write-Log "  TIP: Move a window, scroll, or play a 60fps video during this ${DupSeconds}s test so desktop frames are active!" "Yellow"
    Start-Sleep -Seconds 2
    $dupRep = [SlimFramesDiag.NativeProbe]::ProbeDuplication($DupSeconds)
    $script:ReportData.duplication_probe = $dupRep
    if ($dupRep.Error) {
        Write-Log "  Duplication Error: $($dupRep.Error)" "Red"
        Add-Finding "WARN" "DXGI_DUP" "Direct Desktop Duplication probe failed" $dupRep.Error
    } else {
        Write-Log "  Adapter: $($dupRep.AdapterName)  |  Output: $($dupRep.OutputName)"
        foreach ($run in @($dupRep.RawAcquire100, $dupRep.SlimFramesSimAcquire2)) {
            if ($null -eq $run) { continue }
            Write-Log ""
            Write-Log ("  [{0}]" -f $run.Mode) "White"
            Write-Log ("    Frames:    present={0} ({1:F1} FPS) | mouseOnly={2} | timeouts={3} | accessLost={4} | acc(1/2/3+)={5}/{6}/{7}" -f `
                $run.PresentFrames, $run.EffectiveFps, $run.MouseOnlyUpdates, $run.Timeouts, $run.AccessLost, $run.Acc1, $run.Acc2, $run.Acc3Plus)
            Write-Log ("    Wait ms:   avg={0:F2} max={1:F2} | Present delta ms: min={2:F2} p50={3:F2} p95={4:F2} p99={5:F2} max={6:F2}" -f `
                $run.AcquireWaitAvgMs, $run.AcquireWaitMaxMs, $run.PresentDeltaMinMs, $run.PresentDeltaP50Ms, $run.PresentDeltaP95Ms, $run.PresentDeltaP99Ms, $run.PresentDeltaMaxMs)
            Write-Log ("    Wall ms:   p50={0:F2} p95={1:F2} max={2:F2} | Gaps: >25ms={3}  >35ms={4}" -f `
                $run.WallDeltaP50Ms, $run.WallDeltaP95Ms, $run.WallDeltaMaxMs, $run.PresentGapsOver25Ms, $run.PresentGapsOver35Ms)
            if ($run.First20PresentDeltasMs) {
                Write-Log ("    First 20:  " + (($run.First20PresentDeltasMs | ForEach-Object { "{0:F1}" -f $_ }) -join ", "))
            }
            if ($run.Error) { Write-Log "    Error:     $($run.Error)" "Red" }
        }
        if ($dupRep.RawAcquire100 -and $dupRep.SlimFramesSimAcquire2) {
            $r = $dupRep.RawAcquire100
            $s = $dupRep.SlimFramesSimAcquire2
            if ($r.PresentFrames -ge 20 -and $s.PresentFrames -ge 10) {
                if ($s.PresentGapsOver25Ms -gt ($r.PresentGapsOver25Ms * 2 + 2)) {
                    Add-Finding "CRITICAL" "DXGI_PACING" "SlimFrames' AcquireNextFrame(2)+sleep_until pacing drops/delays WAY more frames than raw AcquireNextFrame(100)" ("Raw gaps>25ms=$($r.PresentGapsOver25Ms) vs Sim gaps>25ms=$($s.PresentGapsOver25Ms)")
                }
                if ($r.Acc2 + $r.Acc3Plus -gt 3) {
                    Add-Finding "WARN" "DXGI_ACCUM" "Desktop Duplication reports coalesced frames (AccumulatedFrames >= 2)" ("acc2=$($r.Acc2) acc3+=$($r.Acc3Plus)")
                }
            }
        }
    }
}

# ------------------------------------------------------------------------------
# SECTION 10: Live slimframes.exe --selftest A/B Isolation Matrix
# ------------------------------------------------------------------------------
if (-not $SkipSelftest -and $resolvedExe) {
    Write-Section "10. SLIMFRAMES --SELFTEST A/B ISOLATION MATRIX (${TestSeconds}s EACH)"
    Write-Log "  Using: $resolvedExe" "White"
    $runningSf = Get-Process -Name "slimframes" -ErrorAction SilentlyContinue
    if ($runningSf) {
        Add-Finding "WARN" "SELFTEST" "SlimFrames daemon is currently running during selftest (may contend for GPU/encoder/DXGI duplication slot)" ("PID=" + (($runningSf | ForEach-Object { $_.Id }) -join ","))
    }
    Write-Log "  TIP: Keep moving/animating content (or a game) on screen during these tests for realistic motion!" "Yellow"

    $tests = New-Object System.Collections.Generic.List[psobject]
    $tests.Add([pscustomobject]@{ name = "01_auto_default";    args = @("backend=auto", "preset=balanced") })
    $tests.Add([pscustomobject]@{ name = "02_amf_balanced";    args = @("backend=amf",  "preset=balanced") })
    $tests.Add([pscustomobject]@{ name = "03_amf_fast";        args = @("backend=amf",  "preset=fast") })
    $tests.Add([pscustomobject]@{ name = "04_amf_quality";     args = @("backend=amf",  "preset=quality") })
    $tests.Add([pscustomobject]@{ name = "05_mf_balanced";     args = @("backend=mf",   "preset=balanced") })
    $tests.Add([pscustomobject]@{ name = "06_mf_fast";         args = @("backend=mf",   "preset=fast") })
    $tests.Add([pscustomobject]@{ name = "07_cfr_on";          args = @("backend=auto", "preset=balanced", "cfr") })
    $tests.Add([pscustomobject]@{ name = "08_no_cursor";       args = @("backend=auto", "preset=balanced", "nocursor") })
    $tests.Add([pscustomobject]@{ name = "09_no_audio";        args = @("backend=auto", "preset=balanced", "noaudio") })
    $tests.Add([pscustomobject]@{ name = "10_720p";            args = @("backend=auto", "preset=balanced", "720") })
    $tests.Add([pscustomobject]@{ name = "11_no_hook";         args = @("backend=auto", "preset=balanced", "nohook") })
    $tests.Add([pscustomobject]@{ name = "12_amf_fast_nocurs"; args = @("backend=amf",  "preset=fast",     "nocursor") })
    $tests.Add([pscustomobject]@{ name = "13_amf_fast_cfr";    args = @("backend=amf",  "preset=fast",     "cfr") })
    if ($IncludeHevc) {
        $tests.Add([pscustomobject]@{ name = "14_hevc_amf";    args = @("hevc", "backend=amf", "preset=balanced") })
        $tests.Add([pscustomobject]@{ name = "15_hevc_mf";     args = @("hevc", "backend=mf",  "preset=balanced") })
    }
    if (-not [string]::IsNullOrWhiteSpace($WindowTitle)) {
        $tests.Add([pscustomobject]@{ name = "16_win_auto";    args = @("window=$WindowTitle", "backend=auto") })
        $tests.Add([pscustomobject]@{ name = "17_win_interop"; args = @("window=$WindowTitle", "interop") })
        $tests.Add([pscustomobject]@{ name = "18_win_pbo";     args = @("window=$WindowTitle", "pbo") })
        $tests.Add([pscustomobject]@{ name = "19_win_nohook";  args = @("window=$WindowTitle", "nohook") })
    }

    # Quick GPU/CPU counter baseline check
    $hasGpuCounter = $false
    try {
        $null = Get-Counter "\GPU Engine(*)\Utilization Percentage" -SampleInterval 1 -MaxSamples 1 -ErrorAction Stop
        $hasGpuCounter = $true
    } catch {}

    foreach ($t in $tests) {
        $outMp4 = Join-Path $videoDir "$($t.name).mp4"
        if (Test-Path $outMp4) { Remove-Item $outMp4 -Force -ErrorAction SilentlyContinue }
        $stdoutFile = Join-Path $OutputDir "tmp_stdout.txt"
        $stderrFile = Join-Path $OutputDir "tmp_stderr.txt"
        $fullArgs = @("--selftest", "$TestSeconds", "`"$outMp4`"") + $t.args

        Write-Log "  Running $($t.name): slimframes.exe $($t.args -join ' ') ..." "Cyan"
        $sw = [System.Diagnostics.Stopwatch]::StartNew()
        $gpuSamples = @()
        $cpuSamples = @()

        $proc = Start-Process -FilePath $resolvedExe -ArgumentList $fullArgs -NoNewWindow -PassThru -RedirectStandardOutput $stdoutFile -RedirectStandardError $stderrFile
        $null = $proc.Handle # force .NET Framework to retain process handle for ExitCode
        while (-not $proc.HasExited) {
            Start-Sleep -Milliseconds 1000
            if ($hasGpuCounter) {
                try {
                    $gc = Get-Counter "\Processor(_Total)\% Processor Time", "\GPU Engine(*engtype_3D)\Utilization Percentage", "\GPU Engine(*engtype_VideoEncode)\Utilization Percentage", "\GPU Engine(*engtype_VideoProcessing)\Utilization Percentage" -ErrorAction SilentlyContinue
                    if ($gc) {
                        $cpuV = ($gc.CounterSamples | Where-Object { $_.Path -match "Processor" } | Measure-Object CookedValue -Average).Average
                        $g3d = ($gc.CounterSamples | Where-Object { $_.Path -match "engtype_3D" } | Measure-Object CookedValue -Sum).Sum
                        $genc = ($gc.CounterSamples | Where-Object { $_.Path -match "VideoEncode" } | Measure-Object CookedValue -Sum).Sum
                        $gvp = ($gc.CounterSamples | Where-Object { $_.Path -match "VideoProcessing" } | Measure-Object CookedValue -Sum).Sum
                        $cpuSamples += [double]$cpuV
                        $gpuSamples += [pscustomobject]@{ d3d = [double]$g3d; enc = [double]$genc; vp = [double]$gvp }
                    }
                } catch {}
            }
        }
        $proc.WaitForExit()
        $proc.Refresh()
        $sw.Stop()
        $exitCode = if ($null -ne $proc.ExitCode) { [int]$proc.ExitCode } else { -1 }
        $exitHex = if ($null -ne $proc.ExitCode) { "0x{0:X8}" -f [BitConverter]::ToUInt32([BitConverter]::GetBytes($exitCode), 0) } else { "NULL" }
        $stdout = if (Test-Path $stdoutFile) { Get-Content $stdoutFile -Raw -ErrorAction SilentlyContinue } else { "" }
        $stderr = if (Test-Path $stderrFile) { Get-Content $stderrFile -Raw -ErrorAction SilentlyContinue } else { "" }
        Remove-Item $stdoutFile, $stderrFile -Force -ErrorAction SilentlyContinue

        $encLine = ""
        $routeLine = ""
        $hookLine = ""
        $fallbackLine = ""
        $capCount = 0
        $encCount = 0
        $lagCount = 0
        if ($stdout -match "encoder:\s*(.+)") { $encLine = $matches[1].Trim() }
        if ($stdout -match "route:\s*(.+)") { $routeLine = $matches[1].Trim() }
        if ($stdout -match "hook:\s*(.+)") { $hookLine = $matches[1].Trim() }
        if ($stdout -match "fallback:\s*(.+)") { $fallbackLine = $matches[1].Trim() }
        if ($stdout -match "captured frames:\s*(\d+)") { $capCount = [int]$matches[1] }
        if ($stdout -match "encoded:\s*(\d+)\s+lagged:\s*(\d+)") { $encCount = [int]$matches[1]; $lagCount = [int]$matches[2] }

        $csvFile = Join-Path $csvDir "$($t.name).csv"
        $mp4Rep = if (Test-Path $outMp4) { [SlimFramesDiag.Mp4Analyzer]::Analyze($outMp4, $csvFile) } else { $null }

        $avgCpu = if ($cpuSamples.Count -gt 0) { ($cpuSamples | Measure-Object -Average).Average } else { -1 }
        $avg3d = if ($gpuSamples.Count -gt 0) { ($gpuSamples | ForEach-Object { $_.d3d } | Measure-Object -Average).Average } else { -1 }
        $avgEnc = if ($gpuSamples.Count -gt 0) { ($gpuSamples | ForEach-Object { $_.enc } | Measure-Object -Average).Average } else { -1 }
        $avgVp = if ($gpuSamples.Count -gt 0) { ($gpuSamples | ForEach-Object { $_.vp } | Measure-Object -Average).Average } else { -1 }

        $row = [ordered]@{
            name = $t.name
            args = ($t.args -join " ")
            exit_code = $exitCode
            exit_hex = $exitHex
            wall_s = [math]::Round($sw.Elapsed.TotalSeconds, 2)
            encoder = $encLine
            route = $routeLine
            hook = $hookLine
            fallback = $fallbackLine
            captured = $capCount
            encoded = $encCount
            lagged = $lagCount
            avg_cpu_pct = [math]::Round($avgCpu, 1)
            avg_gpu_3d_pct = [math]::Round($avg3d, 1)
            avg_gpu_enc_pct = [math]::Round($avgEnc, 1)
            avg_gpu_vp_pct = [math]::Round($avgVp, 1)
            stderr = (Sanitize-Text $stderr).Trim()
            mp4 = $mp4Rep
        }
        $script:ReportData.selftest_matrix += $row

        $mp4Ok = ($null -ne $mp4Rep -and -not $mp4Rep.Error -and $mp4Rep.TotalFrames -gt 0)
        if ($exitCode -ne 0 -and -not $mp4Ok) {
            Write-Log "    EXIT=$exitCode ($exitHex) | stderr: $stderr" "Red"
        } else {
            if ($exitCode -ne 0) {
                Write-Log "    NOTE: EXIT=$exitCode ($exitHex) stderr='$($stderr.Trim())' (MP4 still recorded and analyzed)" "Yellow"
            }
            Write-Log ("    enc='{0}' route='{1}' cap={2} encoded={3} lagged={4} | CPU={5:F0}% 3D={6:F0}% VEnc={7:F0}% VP={8:F0}%" -f `
                $encLine, $routeLine, $capCount, $encCount, $lagCount, $avgCpu, $avg3d, $avgEnc, $avgVp)
            if ($fallbackLine) { Write-Log "    FALLBACK: $fallbackLine" "Yellow" }
            if ($mp4Ok) {
                Write-Log ("    MP4: fps={0:F1} p50={1:F2}ms p95={2:F2}ms p99={3:F2}ms max={4:F2}ms | >1.5x={5} >2x={6} <1ms={7} 1%low={8:F1} score={9:F1}" -f `
                    $mp4Rep.AvgFps, $mp4Rep.P50DeltaMs, $mp4Rep.P95DeltaMs, $mp4Rep.P99DeltaMs, $mp4Rep.MaxDeltaMs, `
                    $mp4Rep.DropsOver1_5x, $mp4Rep.DropsOver2x, $mp4Rep.TinyUnder1Ms, $mp4Rep.OnePercentLowFps, $mp4Rep.SmoothnessScore)
            }
        }
        if (-not $KeepVideos -and (Test-Path $outMp4)) {
            Remove-Item $outMp4 -Force -ErrorAction SilentlyContinue
        }
    }

    # Print side-by-side summary table
    Write-Log ""
    Write-Log "  === A/B ISOLATION COMPARISON TABLE ===" "White"
    Write-Log ("  {0,-20} {1,-22} {2,4} {3,4} {4,4} {5,5} {6,6} {7,6} {8,6} {9,6} {10,4} {11,4} {12,5} {13,5}" -f `
        "Test", "Encoder", "Cap", "Enc", "Lag", "FPS", "p50", "p95", "p99", "Max", ">2x", "<1m", "1%Lo", "Score") "White"
    Write-Log ("  " + ("-" * 118)) "DarkGray"
    foreach ($r in $script:ReportData.selftest_matrix) {
        if ($null -eq $r.mp4 -or $r.mp4.Error -or $r.mp4.TotalFrames -le 0) {
            Write-Log ("  {0,-20} FAILED (exit={1} {2})" -f $r.name, $r.exit_code, $r.exit_hex) "Red"
            continue
        }
        $m = $r.mp4
        $shortEnc = if ($r.encoder.Length -gt 22) { $r.encoder.Substring(0, 22) } else { $r.encoder }
        Write-Log ("  {0,-20} {1,-22} {2,4} {3,4} {4,4} {5,5:F1} {6,6:F1} {7,6:F1} {8,6:F1} {9,6:F1} {10,4} {11,4} {12,5:F1} {13,5:F1}" -f `
            $r.name, $shortEnc, $r.captured, $r.encoded, $r.lagged, $m.AvgFps, `
            $m.P50DeltaMs, $m.P95DeltaMs, $m.P99DeltaMs, $m.MaxDeltaMs, `
            $m.DropsOver2x, $m.TinyUnder1Ms, $m.OnePercentLowFps, $m.SmoothnessScore)
    }

    # Automated delta findings across A/B tests
    $byName = @{}
    foreach ($r in $script:ReportData.selftest_matrix) {
        if ($r.mp4 -and -not $r.mp4.Error -and $r.mp4.TotalFrames -gt 0) { $byName[$r.name] = $r }
    }
    if ($byName.ContainsKey("02_amf_balanced") -and $byName.ContainsKey("05_mf_balanced")) {
        $amf = $byName["02_amf_balanced"].mp4
        $mf  = $byName["05_mf_balanced"].mp4
        if ($mf.SmoothnessScore -gt ($amf.SmoothnessScore + 12)) {
            Add-Finding "CRITICAL" "AB_BACKEND" "Media Foundation is MUCH smoother than direct AMD AMF!" ("MF score={0:F1} (p99={1:F1}ms) vs AMF score={2:F1} (p99={3:F1}ms)" -f $mf.SmoothnessScore, $mf.P99DeltaMs, $amf.SmoothnessScore, $amf.P99DeltaMs)
        } elseif ($amf.SmoothnessScore -gt ($mf.SmoothnessScore + 12)) {
            Add-Finding "INFO" "AB_BACKEND" "Direct AMD AMF is MUCH smoother than Media Foundation" ("AMF score={0:F1} vs MF score={1:F1}" -f $amf.SmoothnessScore, $mf.SmoothnessScore)
        }
    }
    if ($byName.ContainsKey("02_amf_balanced") -and $byName.ContainsKey("03_amf_fast")) {
        $bal = $byName["02_amf_balanced"].mp4
        $fst = $byName["03_amf_fast"].mp4
        if ($fst.SmoothnessScore -gt ($bal.SmoothnessScore + 12)) {
            Add-Finding "CRITICAL" "AB_PRESET" "AMF Fast preset is MUCH smoother than AMF Balanced preset!" ("Fast score={0:F1} (p99={1:F1}ms) vs Bal score={2:F1} (p99={3:F1}ms)" -f $fst.SmoothnessScore, $fst.P99DeltaMs, $bal.SmoothnessScore, $bal.P99DeltaMs)
        }
    }
    if ($byName.ContainsKey("01_auto_default") -and $byName.ContainsKey("08_no_cursor")) {
        $cur = $byName["01_auto_default"].mp4
        $noc = $byName["08_no_cursor"].mp4
        if ($noc.SmoothnessScore -gt ($cur.SmoothnessScore + 10)) {
            Add-Finding "CRITICAL" "AB_CURSOR" "Disabling cursor overlay (enabling convert_direct zero-copy) significantly improved smoothness!" ("NoCursor score={0:F1} vs Cursor score={1:F1}" -f $noc.SmoothnessScore, $cur.SmoothnessScore)
        }
    }
    if ($byName.ContainsKey("01_auto_default") -and $byName.ContainsKey("07_cfr_on")) {
        $vfr = $byName["01_auto_default"].mp4
        $cfr = $byName["07_cfr_on"].mp4
        if ($cfr.SmoothnessScore -gt ($vfr.SmoothnessScore + 10)) {
            Add-Finding "WARN" "AB_CFR" "CFR mode produced much smoother MP4 frame spacing than VFR mode" ("CFR score={0:F1} vs VFR score={1:F1}" -f $cfr.SmoothnessScore, $vfr.SmoothnessScore)
        }
    }
    if ($byName.ContainsKey("01_auto_default") -and $byName.ContainsKey("09_no_audio")) {
        $aud = $byName["01_auto_default"].mp4
        $noa = $byName["09_no_audio"].mp4
        if ($noa.SmoothnessScore -gt ($aud.SmoothnessScore + 12)) {
            Add-Finding "CRITICAL" "AB_AUDIO" "Disabling audio significantly improved smoothness (WASAPI/AAC/muxing contention)" ("NoAudio score={0:F1} vs Audio score={1:F1}" -f $noa.SmoothnessScore, $aud.SmoothnessScore)
        }
    }
    if ($byName.ContainsKey("01_auto_default") -and $byName.ContainsKey("10_720p")) {
        $p1080 = $byName["01_auto_default"].mp4
        $p720  = $byName["10_720p"].mp4
        if ($p720.SmoothnessScore -gt ($p1080.SmoothnessScore + 12)) {
            Add-Finding "CRITICAL" "AB_RES" "720p is MUCH smoother than 1080p (GPU VideoProcessor or VCE throughput bottleneck at 1080p)" ("720p score={0:F1} vs 1080p score={1:F1}" -f $p720.SmoothnessScore, $p1080.SmoothnessScore)
        }
    }
} elseif (-not $SkipSelftest -and -not $resolvedExe) {
    Write-Section "10. SLIMFRAMES --SELFTEST A/B ISOLATION MATRIX"
    Add-Finding "WARN" "SELFTEST" "slimframes.exe was not found automatically, so live A/B tests were skipped" "Re-run with -ExePath C:\path\to\slimframes.exe"
}

# ------------------------------------------------------------------------------
# SECTION 11: Crash Forensics (Event Viewer, WER, CrashDumps, TDRs, Updater)
# ------------------------------------------------------------------------------
Write-Section "11. CRASH FORENSICS, SETTINGS-CHANGE RESTARTS, AND DRIVER RESETS"

$crashData = [ordered]@{
    event_log_crashes = @()
    event_log_hangs = @()
    display_tdr_events = @()
    crash_dumps = @()
    wer_reports = @()
    update_artifacts = @()
}

$since = (Get-Date).AddDays(-14)

# Application Error (1000), Application Hang (1002), WER (1001)
try {
    $appEvents = Get-WinEvent -FilterHashtable @{ LogName = "Application"; Id = 1000, 1001, 1002; StartTime = $since } -MaxEvents 400 -ErrorAction SilentlyContinue
    if ($appEvents) {
        foreach ($ev in $appEvents) {
            $msg = if ($ev.Message) { $ev.Message } else { "" }
            if ($msg -match "slimframes" -or $msg -match "amfrt64" -or $msg -match "amdh264" -or $msg -match "amdenc" -or $msg -match "nvEncodeAPI") {
                $faultApp = ""
                $faultAppVer = ""
                $faultMod = ""
                $faultModVer = ""
                $excCode = ""
                $faultOff = ""
                if ($msg -match "Faulting application name:\s*([^,]+),\s*version:\s*([^,]+)") { $faultApp = $matches[1].Trim(); $faultAppVer = $matches[2].Trim() }
                if ($msg -match "Faulting module name:\s*([^,]+),\s*version:\s*([^,]+)") { $faultMod = $matches[1].Trim(); $faultModVer = $matches[2].Trim() }
                if ($msg -match "Exception code:\s*(0x[0-9a-fA-F]+)") { $excCode = $matches[1].Trim() }
                if ($msg -match "Fault offset:\s*(0x[0-9a-fA-F]+)") { $faultOff = $matches[1].Trim() }

                $rec = [ordered]@{
                    time = $ev.TimeCreated.ToString("yyyy-MM-dd HH:mm:ss")
                    event_id = $ev.Id
                    fault_app = $faultApp
                    fault_app_ver = $faultAppVer
                    fault_module = $faultMod
                    fault_module_ver = $faultModVer
                    exception_code = $excCode
                    fault_offset = $faultOff
                    message = (Sanitize-Text ($msg -replace "\r?\n", " | "))
                }
                if ($ev.Id -eq 1002) {
                    $crashData.event_log_hangs += $rec
                    Write-Log "  [HANG]  $($rec.time) EventId=1002 app=$faultApp" "Yellow"
                } elseif ($ev.Id -eq 1000) {
                    $crashData.event_log_crashes += $rec
                    Write-Log "  [CRASH] $($rec.time) app=$faultApp($faultAppVer) mod=$faultMod($faultModVer) exc=$excCode off=$faultOff" "Red"
                } else {
                    Write-Log "  [WER]   $($rec.time) EventId=1001 $($rec.message.Substring(0, [math]::Min(180, $rec.message.Length)))" "DarkGray"
                }
            }
        }
    }
} catch {
    Write-Log "  Could not query Application event log: $($_.Exception.Message)" "DarkGray"
}

if ($crashData.event_log_crashes.Count -gt 0) {
    $modSummary = ($crashData.event_log_crashes | Group-Object { "$($_.fault_module) [$($_.exception_code)]" } | Sort-Object Count -Descending | ForEach-Object { "$($_.Name) x$($_.Count)" }) -join ", "
    Add-Finding "CRITICAL" "CRASH" "Found $($crashData.event_log_crashes.Count) SlimFrames/encoder crash events in last 14 days" $modSummary
    $unknownAv = @($crashData.event_log_crashes | Where-Object { $_.exception_code -eq "0xc0000005" -and ($_.fault_module -match "unknown|amfrt64") })
    if ($unknownAv.Count -gt 0) {
        Add-Finding "CRITICAL" "CRASH_AMF" "Access violations in unknown/amfrt64.dll match use-after-FreeLibrary on AmfEncoder drop during settings changes!" "$($unknownAv.Count) matching crash(es)"
    }
} else {
    Write-Log "  No SlimFrames/encoder Event ID 1000 crashes found in last 14 days." "Green"
}

# Display TDR / driver reset events (4101)
try {
    $tdrs = Get-WinEvent -FilterHashtable @{ LogName = "System"; Id = 4101; StartTime = $since } -MaxEvents 50 -ErrorAction SilentlyContinue
    if ($tdrs) {
        foreach ($ev in $tdrs) {
            $tMsg = Sanitize-Text ($ev.Message -replace "\r?\n", " ")
            $crashData.display_tdr_events += [ordered]@{ time = $ev.TimeCreated.ToString("yyyy-MM-dd HH:mm:ss"); message = $tMsg }
            Write-Log "  [TDR]   $($ev.TimeCreated.ToString('yyyy-MM-dd HH:mm:ss')) $tMsg" "Yellow"
        }
        Add-Finding "WARN" "GPU_TDR" "Found $($crashData.display_tdr_events.Count) display driver reset (TDR) events in last 14 days"
    } else {
        Write-Log "  No display driver TDR resets (Event 4101) found in last 14 days." "Green"
    }
} catch {}

# CrashDumps
$dumpDir = Join-Path $env:LOCALAPPDATA "CrashDumps"
if (Test-Path $dumpDir) {
    Get-ChildItem -Path $dumpDir -Filter "*slimframes*" -ErrorAction SilentlyContinue | Sort-Object LastWriteTime -Descending | Select-Object -First 10 | ForEach-Object {
        $dInfo = [ordered]@{ name = $_.Name; path = (Sanitize-Text $_.FullName); size_mb = [math]::Round($_.Length / 1MB, 2); time = $_.LastWriteTime.ToString("yyyy-MM-dd HH:mm:ss") }
        $crashData.crash_dumps += $dInfo
        Write-Log "  [DUMP]  $($dInfo.time) $($dInfo.name) ($($dInfo.size_mb) MB)" "Red"
    }
}

# WER ReportArchive / ReportQueue
$werRoots = @(
    (Join-Path $env:LOCALAPPDATA "Microsoft\Windows\WER\ReportArchive"),
    (Join-Path $env:LOCALAPPDATA "Microsoft\Windows\WER\ReportQueue"),
    (Join-Path $env:ProgramData "Microsoft\Windows\WER\ReportArchive"),
    (Join-Path $env:ProgramData "Microsoft\Windows\WER\ReportQueue")
)
foreach ($wr in $werRoots) {
    if (-not (Test-Path $wr)) { continue }
    Get-ChildItem -Path $wr -Directory -Filter "*slimframes*" -ErrorAction SilentlyContinue | Sort-Object LastWriteTime -Descending | Select-Object -First 8 | ForEach-Object {
        $rw = Join-Path $_.FullName "Report.wer"
        $sigLines = @()
        if (Test-Path $rw) {
            try {
                $content = Get-Content $rw -ErrorAction Stop
                $sigLines = @($content | Where-Object { $_ -match "^(EventType|Sig\[\d+\]|DynamicSig\[\d+\]|NsAppName|AppName)=" } | Select-Object -First 16)
            } catch {}
        }
        $wEntry = [ordered]@{ folder = $_.Name; time = $_.LastWriteTime.ToString("yyyy-MM-dd HH:mm:ss"); signatures = $sigLines }
        $crashData.wer_reports += $wEntry
        Write-Log "  [WER_ARCHIVE] $($wEntry.time) $($wEntry.folder)" "Yellow"
        foreach ($sl in $sigLines) {
            Write-Log "    $sl" "DarkGray"
        }
    }
}

# Auto-update / temp relaunch leftovers & settings.json last_recording check
$tempDir = [System.IO.Path]::GetTempPath()
Get-ChildItem -Path $tempDir -Filter "*slimframes*" -ErrorAction SilentlyContinue | Select-Object -First 10 | ForEach-Object {
    $szMb = if ($_.PSIsContainer) { 0 } else { [math]::Round($_.Length / 1MB, 2) }
    $uInfo = [ordered]@{ name = $_.Name; is_dir = [bool]$_.PSIsContainer; size_mb = $szMb; time = $_.LastWriteTime.ToString("yyyy-MM-dd HH:mm:ss") }
    $crashData.update_artifacts += $uInfo
    Write-Log "  [TEMP]  $($uInfo.time) $($uInfo.name) ($(if ($uInfo.is_dir) { 'dir' } else { "$($uInfo.size_mb) MB" }))" "DarkGray"
}
if ($activeConfigObj) {
    $lr = if ($activeConfigObj.PSObject.Properties["last_recording"]) { $activeConfigObj.last_recording } else { $null }
    $au = if ($activeConfigObj.PSObject.Properties["auto_update"]) { $activeConfigObj.auto_update } else { $null }
    Write-Log "  Config flags:  auto_update=$au  last_recording=$(if ($lr) { $lr } else { 'null' })"
    if ($lr) {
        Add-Finding "WARN" "CRASH_HINT" "settings.json still has non-null last_recording (previous recording did not finalize cleanly or crashed)" "$lr"
    }
}

# Static source-level hazard note for AMD GPU users
if ($script:ReportData.amf_probe -and $script:ReportData.amf_probe.AmdAdapterFound) {
    Add-Finding "INFO" "AMF_DROP" "Note: SlimFrames v0.5.1 drops AmfRuntime (FreeLibrary(amfrt64.dll)) before releasing context/component AmfPtr fields on settings change or exit" "Known crash hazard on AMD GPUs"
}

$script:ReportData.crash_forensics = $crashData

# ------------------------------------------------------------------------------
# SECTION 12: Live Settings-Change / Rapid Teardown Crash Reproducer
# ------------------------------------------------------------------------------
if (-not $SkipCrashTest -and $resolvedExe) {
    Write-Section "12. LIVE SETTINGS-CHANGE AND ENCODER TEARDOWN CRASH REPRODUCER"
    Write-Log "  Tests rapid start/stop/reopen cycles matching what happens when users change settings." "DarkGray"

    $teardownSeq = @(
        [pscustomobject]@{ name = "cycle_01_auto_bal";   args = @("backend=auto", "preset=balanced") },
        [pscustomobject]@{ name = "cycle_02_auto_fast";  args = @("backend=auto", "preset=fast") },
        [pscustomobject]@{ name = "cycle_03_amf_bal";    args = @("backend=amf",  "preset=balanced") },
        [pscustomobject]@{ name = "cycle_04_amf_qual";   args = @("backend=amf",  "preset=quality") },
        [pscustomobject]@{ name = "cycle_05_mf_bal";     args = @("backend=mf",   "preset=balanced") },
        [pscustomobject]@{ name = "cycle_06_amf_back";   args = @("backend=amf",  "preset=fast") },
        [pscustomobject]@{ name = "cycle_07_cfr_on";     args = @("backend=auto", "cfr") },
        [pscustomobject]@{ name = "cycle_08_no_cursor";  args = @("backend=auto", "nocursor") },
        [pscustomobject]@{ name = "cycle_09_720p";       args = @("backend=auto", "720") },
        [pscustomobject]@{ name = "cycle_10_1080p_ag";   args = @("backend=auto", "preset=balanced") }
    )

    $crashCount = 0
    foreach ($tc in $teardownSeq) {
        $cycleStart = Get-Date
        $outMp4 = Join-Path $videoDir "$($tc.name).mp4"
        if (Test-Path $outMp4) { Remove-Item $outMp4 -Force -ErrorAction SilentlyContinue }
        $stdoutFile = Join-Path $OutputDir "tmp_tc_out.txt"
        $stderrFile = Join-Path $OutputDir "tmp_tc_err.txt"
        $fullArgs = @("--selftest", "2", "`"$outMp4`"") + $tc.args

        $p = Start-Process -FilePath $resolvedExe -ArgumentList $fullArgs -NoNewWindow -PassThru -RedirectStandardOutput $stdoutFile -RedirectStandardError $stderrFile
        $null = $p.Handle
        $exited = $p.WaitForExit(20000)
        if (-not $exited) {
            try { $p.Kill() } catch {}
            $exitCode = -999999
            $exitHex = "TIMEOUT"
        } else {
            $p.WaitForExit()
            $p.Refresh()
            $exitCode = if ($null -ne $p.ExitCode) { [int]$p.ExitCode } else { -1 }
            $uExit = [BitConverter]::ToUInt32([BitConverter]::GetBytes($exitCode), 0)
            $exitHex = "0x{0:X8}" -f $uExit
        }

        $stderr = if (Test-Path $stderrFile) { (Get-Content $stderrFile -Raw -ErrorAction SilentlyContinue) } else { "" }
        $stdout = if (Test-Path $stdoutFile) { (Get-Content $stdoutFile -Raw -ErrorAction SilentlyContinue) } else { "" }
        Remove-Item $stdoutFile, $stderrFile -Force -ErrorAction SilentlyContinue
        if (-not $KeepVideos -and (Test-Path $outMp4)) { Remove-Item $outMp4 -Force -ErrorAction SilentlyContinue }

        $encUsed = ""
        if ($stdout -match "encoder:\s*(.+)") { $encUsed = $matches[1].Trim() }

        $newCrashMsg = ""
        if ($exitCode -ne 0) {
            Start-Sleep -Milliseconds 600
            try {
                $nev = Get-WinEvent -FilterHashtable @{ LogName = "Application"; Id = 1000; StartTime = $cycleStart.AddSeconds(-2) } -MaxEvents 5 -ErrorAction SilentlyContinue |
                    Where-Object { $_.Message -match "slimframes" } | Select-Object -First 1
                if ($nev) {
                    $fm = if ($nev.Message -match "Faulting module name:\s*([^,]+)") { $matches[1].Trim() } else { "unknown" }
                    $ec = if ($nev.Message -match "Exception code:\s*(0x[0-9a-fA-F]+)") { $matches[1].Trim() } else { "unknown" }
                    $fo = if ($nev.Message -match "Fault offset:\s*(0x[0-9a-fA-F]+)") { $matches[1].Trim() } else { "unknown" }
                    $newCrashMsg = "mod=$fm exc=$ec off=$fo"
                }
            } catch {}
        }

        $isHardCrash = ($exitCode -lt 0) -or ($exitCode -gt 1)
        $statusColor = if ($isHardCrash) { "Red" } elseif ($exitCode -ne 0) { "Yellow" } else { "Green" }
        $extra = if ($newCrashMsg) { " | EVENT: $newCrashMsg" } elseif ($stderr) { " | err: $($stderr.Trim())" } else { "" }
        Write-Log ("  {0,-20} exit={1} ({2,-10}) enc='{3}'{4}" -f $tc.name, $exitCode, $exitHex, $encUsed, $extra) $statusColor

        $script:ReportData.teardown_tests += [ordered]@{
            name = $tc.name
            args = ($tc.args -join " ")
            exit_code = $exitCode
            exit_hex = $exitHex
            encoder = $encUsed
            hard_crash = $isHardCrash
            event_crash = $newCrashMsg
            stderr = (Sanitize-Text $stderr).Trim()
        }

        if ($isHardCrash) {
            $crashCount++
            Add-Finding "CRITICAL" "TEARDOWN_CRASH" "Hard crash reproduced in $($tc.name) during teardown/restart!" "$exitHex ($exitCode) enc=$encUsed $newCrashMsg"
        }
    }

    if ($crashCount -eq 0) {
        Add-Finding "OK" "TEARDOWN" "All $($teardownSeq.Count) rapid teardown/restart cycles exited cleanly (no hard crash reproduced in --selftest)"
    }

    # Test 2: overlapping concurrent session teardown/open (matches daemon.rs stop_idle_session + start_replay)
    Write-Log ""
    Write-Log "  Testing 2 overlapping start/stop pairs (mimics daemon.rs changing settings while replay stops)..." "DarkGray"
    for ($pair = 1; $pair -le 2; $pair++) {
        $mp1 = Join-Path $videoDir "overlap_${pair}a.mp4"
        $mp2 = Join-Path $videoDir "overlap_${pair}b.mp4"
        $o1 = Join-Path $OutputDir "tmp_ov1_out.txt"
        $r1 = Join-Path $OutputDir "tmp_ov1_err.txt"
        $o2 = Join-Path $OutputDir "tmp_ov2_out.txt"
        $r2 = Join-Path $OutputDir "tmp_ov2_err.txt"
        $p1 = Start-Process -FilePath $resolvedExe -ArgumentList @("--selftest", "2", "`"$mp1`"", "backend=auto", "preset=balanced") -NoNewWindow -PassThru -RedirectStandardOutput $o1 -RedirectStandardError $r1
        $null = $p1.Handle
        Start-Sleep -Milliseconds 1800
        $p2 = Start-Process -FilePath $resolvedExe -ArgumentList @("--selftest", "2", "`"$mp2`"", "backend=auto", "preset=fast") -NoNewWindow -PassThru -RedirectStandardOutput $o2 -RedirectStandardError $r2
        $null = $p2.Handle
        $ok1 = $p1.WaitForExit(15000)
        $ok2 = $p2.WaitForExit(15000)
        if (-not $ok1) { try { $p1.Kill() } catch {} } else { $p1.Refresh() }
        if (-not $ok2) { try { $p2.Kill() } catch {} } else { $p2.Refresh() }
        $ec1 = if ($ok1 -and $null -ne $p1.ExitCode) { [int]$p1.ExitCode } else { 0 }
        $ec2 = if ($ok2 -and $null -ne $p2.ExitCode) { [int]$p2.ExitCode } else { 0 }
        $e1 = if ($ok1) { "0x{0:X8}" -f [BitConverter]::ToUInt32([BitConverter]::GetBytes($ec1), 0) } else { "TIMEOUT" }
        $e2 = if ($ok2) { "0x{0:X8}" -f [BitConverter]::ToUInt32([BitConverter]::GetBytes($ec2), 0) } else { "TIMEOUT" }
        Remove-Item $o1, $r1, $o2, $r2 -Force -ErrorAction SilentlyContinue
        if (-not $KeepVideos) { Remove-Item $mp1, $mp2 -Force -ErrorAction SilentlyContinue }
        $hard1 = $ok1 -and ($ec1 -lt 0 -or $ec1 -gt 1)
        $hard2 = $ok2 -and ($ec2 -lt 0 -or $ec2 -gt 1)
        $ovColor = if ($hard1 -or $hard2) { "Red" } else { "Green" }
        Write-Log "  overlap_pair_$pair       p1=$e1  p2=$e2" $ovColor
        $script:ReportData.teardown_tests += [ordered]@{ name = "overlap_pair_$pair"; p1_exit = $e1; p2_exit = $e2; hard_crash = ($hard1 -or $hard2) }
        if ($hard1 -or $hard2) {
            Add-Finding "CRITICAL" "OVERLAP_CRASH" "Hard crash reproduced during overlapping session teardown/start (pair $pair)!" "p1=$e1 p2=$e2"
        }
    }
} elseif (-not $SkipCrashTest -and -not $resolvedExe) {
    Write-Section "12. LIVE SETTINGS-CHANGE AND ENCODER TEARDOWN CRASH REPRODUCER"
    Add-Finding "WARN" "TEARDOWN" "slimframes.exe not found, teardown crash reproducer skipped" "Re-run with -ExePath C:\path\to\slimframes.exe"
}

# ------------------------------------------------------------------------------
# SECTION 13: Final Summary & Findings
# ------------------------------------------------------------------------------
Write-Section "13. DIAGNOSTIC SUMMARY AND FINDINGS"

$crits = @($script:Findings | Where-Object { $_.severity -eq "CRITICAL" })
$warns = @($script:Findings | Where-Object { $_.severity -eq "WARN" })
Write-Log "  Totals: $($crits.Count) CRITICAL  |  $($warns.Count) WARN  |  $($script:Findings.Count) total findings" "White"
foreach ($f in $crits) {
    Write-Log "  !! CRITICAL [$($f.area)] $($f.message) $(if ($f.evidence) { '| ' + $f.evidence })" "Red"
}
foreach ($f in $warns) {
    Write-Log "  !  WARN     [$($f.area)] $($f.message) $(if ($f.evidence) { '| ' + $f.evidence })" "Yellow"
}

Write-Log ""
Write-Log "  Saved full text report: $reportPath" "Green"
Write-Log "  Saved structured JSON:  $jsonPath" "Green"
Write-Log "  Saved per-frame CSVs:   $csvDir" "Green"
Write-Log "  Share report.txt (and optionally report.json) to diagnose and fix the exact cause." "White"

Save-Report

if (-not $NoPause) {
    Write-Host ""
    Read-Host "Press Enter to exit" | Out-Null
}
