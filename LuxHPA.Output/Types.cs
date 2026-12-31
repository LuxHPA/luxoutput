// SPDX-FileCopyrightText: 2026 Simone Filippini <info@simonefilippini.it>
// SPDX-License-Identifier: GPL-3.0-or-later

namespace LuxHPA.Output;

/// <summary>The result of a call, as <c>LUX_OK</c> and the <c>LUX_ERR_*</c> codes</summary>
public enum OutputStatus
{
    /// <summary>The call succeeded</summary>
    Ok = 0,
    /// <summary>An argument or state the call cannot take</summary>
    Invalid = -1,
    /// <summary>Another process or stream holds the device</summary>
    Busy = -2,
    /// <summary>The device does not open the request exactly</summary>
    Refused = -3,
    /// <summary>The device is gone or its stream failed: close and reopen</summary>
    Lost = -4,
    /// <summary>The backend is not in this build</summary>
    Unsupported = -5,
    /// <summary>A system call failed</summary>
    Native = -6,
    /// <summary>A flush did not complete in time</summary>
    Timeout = -7,
    /// <summary>Hardware volume asked of a device without a usable control</summary>
    Volume = -8,
    /// <summary>When the frames drained play is unknown: the output is lost, close and reopen</summary>
    Completion = -9,
}

/// <summary>A native output API</summary>
public enum Backend : uint
{
    /// <summary>ALSA, on Linux</summary>
    Alsa = 1,
    /// <summary>CoreAudio, on macOS</summary>
    CoreAudio = 2,
    /// <summary>OSS, on FreeBSD</summary>
    Oss = 3,
    /// <summary>WASAPI, on Windows</summary>
    Wasapi = 4,
    /// <summary>ASIO, on Windows builds with the ASIO SDK</summary>
    Asio = 5,
    /// <summary>A USB DAC driven by the library, on Android</summary>
    AndroidUsb = 6,
    /// <summary>The built-in DAC on the native AudioTrack, on Android</summary>
    AndroidBuiltInDac = 7,
    /// <summary>An AudioTrack with the bit-perfect mixer, on Android 14 and newer</summary>
    AndroidBitPerfect = 8,
    /// <summary>A direct AudioTrack in offload, on Android</summary>
    AndroidDirectOffload = 9,
    /// <summary>A direct AudioTrack with HW A/V sync, on Android</summary>
    AndroidDirectHwAvSync = 10,
    /// <summary>OpenSL ES on a direct output, on Android</summary>
    AndroidDirectOpenSl = 11,
    /// <summary>AAudio in exclusive mode, on Android</summary>
    AndroidAAudioExclusive = 12,
    /// <summary>AAudio in shared mode, on Android</summary>
    AndroidAAudioShared = 13,
    /// <summary>An AudioTrack through the mixer, on Android</summary>
    AndroidAudioTrack = 14,
    /// <summary>OpenSL ES through the mixer, on Android</summary>
    AndroidOpenSl = 15,
}

/// <summary>PCM storage of one sample of one channel</summary>
public enum PcmFormat : uint
{
    /// <summary>16-bit little-endian</summary>
    S16Le = 1,
    /// <summary>16-bit big-endian</summary>
    S16Be = 2,
    /// <summary>24 bits in three bytes, little-endian</summary>
    S24PackedLe = 3,
    /// <summary>24 bits in three bytes, big-endian</summary>
    S24PackedBe = 4,
    /// <summary>24 bits right-aligned and sign-extended in four bytes, little-endian</summary>
    S24In32Le = 5,
    /// <summary>32-bit little-endian</summary>
    S32Le = 6,
    /// <summary>32-bit big-endian</summary>
    S32Be = 7,
    /// <summary>32-bit float carrying 24 bits, little-endian</summary>
    F32Le = 8,
}

/// <summary>DSD storage of one channel: native DSD in a word, or DoP in a PCM carrier</summary>
public enum DsdFormat : uint
{
    /// <summary>8 bits, first bit most significant</summary>
    U8 = 1,
    /// <summary>8 bits, first bit least significant</summary>
    U8Lsb = 2,
    /// <summary>16-bit little-endian word, earliest byte most significant</summary>
    U16Le = 3,
    /// <summary>16-bit big-endian word, earliest byte first</summary>
    U16Be = 4,
    /// <summary>32-bit little-endian word, earliest byte most significant</summary>
    U32Le = 5,
    /// <summary>32-bit big-endian word, earliest byte first</summary>
    U32Be = 6,
    /// <summary>32 bits, bytes in order, first bit of each least significant</summary>
    U32BeLsb = 7,
    /// <summary>8 bits in the high byte of a 16-bit little-endian container</summary>
    U8In16Le = 8,
    /// <summary>8 bits in the high byte of a 24-bit little-endian container</summary>
    U8In24Le = 9,
    /// <summary>8 bits in the high byte of a 32-bit little-endian container</summary>
    U8In32Le = 10,
    /// <summary>16 bits in the high bytes of a 24-bit little-endian container</summary>
    U16In24Le = 11,
    /// <summary>16 bits in the high bytes of a 32-bit little-endian container</summary>
    U16In32Le = 12,
    /// <summary>DoP, packed 24-bit little-endian</summary>
    DopPacked24Le = 13,
    /// <summary>DoP, 24 bits left-aligned in 32-bit little-endian</summary>
    DopS32LeftLe = 14,
    /// <summary>DoP, 24 bits right-aligned in 32-bit little-endian</summary>
    Dop24In32Le = 15,
    /// <summary>DoP, packed 24-bit big-endian</summary>
    DopPacked24Be = 16,
    /// <summary>DoP, 24 bits left-aligned in 32-bit big-endian</summary>
    DopS32LeftBe = 17,
}

/// <summary>A native DSD word a device query reports</summary>
public enum DsdWord : uint
{
    /// <summary>8 bits</summary>
    U8 = 1,
    /// <summary>16-bit little-endian</summary>
    U16Le = 2,
    /// <summary>16-bit big-endian</summary>
    U16Be = 3,
    /// <summary>32-bit little-endian</summary>
    U32Le = 4,
    /// <summary>32-bit big-endian</summary>
    U32Be = 5,
}

/// <summary>Device access</summary>
public enum Access : uint
{
    /// <summary>In a support: the support holds for both accesses</summary>
    Any = 0,
    /// <summary>Through the system mixer</summary>
    Shared = 1,
    /// <summary>Held by the player alone</summary>
    Exclusive = 2,
}

/// <summary>Who applies the volume</summary>
public enum VolumeMode : uint
{
    /// <summary>The player, on the samples</summary>
    Software = 0,
    /// <summary>The control of the device</summary>
    Hardware = 1,
    /// <summary>Nobody</summary>
    Fixed = 2,
}

/// <summary>ALSA transfer method</summary>
public enum AlsaIo : uint
{
    /// <summary>Memory-mapped, then read/write</summary>
    Auto = 0,
    /// <summary>Read/write</summary>
    Rw = 1,
    /// <summary>Memory-mapped</summary>
    Mmap = 2,
}

/// <summary>ALSA open workarounds</summary>
[Flags]
public enum AlsaFlags : uint
{
    /// <summary>None</summary>
    None = 0,
    /// <summary>Opens the device twice before playing</summary>
    DoubleOpen = 1,
    /// <summary>Opens PCM at 44.1 kHz on a native DSD transition</summary>
    PcmBridge = 2,
}

/// <summary>Level of a log line of the library, from the least verbose</summary>
public enum LogLevel : uint
{
    /// <summary>Errors</summary>
    Error = 0,
    /// <summary>Warnings</summary>
    Warn = 1,
    /// <summary>Information</summary>
    Info = 2,
    /// <summary>Debugging</summary>
    Debug = 3,
}

/// <summary>What an output carries</summary>
public enum SampleKind : uint
{
    /// <summary>PCM, in a <see cref="PcmFormat"/></summary>
    Pcm = 1,
    /// <summary>DSD, in a <see cref="DsdFormat"/></summary>
    Dsd = 2,
}

/// <summary>What a support of a device query describes</summary>
public enum SupportKind : uint
{
    /// <summary>PCM: the format is a <see cref="PcmFormat"/>, the rates in Hz</summary>
    Pcm = 1,
    /// <summary>Native DSD: the format is a <see cref="DsdWord"/>, the rates are DSD bit rates per
    /// channel</summary>
    NativeDsd = 2,
    /// <summary>DoP: the format is the <see cref="PcmFormat"/> carrier, the rates are DSD bit rates</summary>
    Dop = 3,
}

/// <summary>What a hardware level counts</summary>
public enum LevelKind : uint
{
    /// <summary>The control did not read back</summary>
    None = 0,
    /// <summary>Hundredths of a dB per channel</summary>
    Decibels = 1,
    /// <summary>Raw steps within the range of the control</summary>
    Steps = 2,
}

/// <summary>A call of the library failed</summary>
/// <param name="status">The <c>LUX_ERR_*</c> code</param>
/// <param name="nativeCode">The code of the system, 0 when there is none</param>
/// <param name="message">The reason the library gives</param>
public sealed class OutputException(OutputStatus status, int nativeCode, string message) : Exception(message)
{
    /// <summary>The <c>LUX_ERR_*</c> code</summary>
    public OutputStatus Status { get; } = status;

    /// <summary>The code of the system, 0 when there is none</summary>
    public int NativeCode { get; } = nativeCode;
}

/// <summary>The device to open or query and the backend parameters; a zero takes the default of
/// the backend</summary>
public sealed record OutputConfig
{
    /// <summary>The backend</summary>
    public required Backend Backend { get; init; }
    /// <summary>The full ID as <see cref="NativeOutput.Devices"/> lists it; null for the default</summary>
    public string? Device { get; init; }
    /// <summary>The ALSA control of <c>-V</c>; with ASIO, the WASAPI endpoint of the DAC</summary>
    public string? Mixer { get; init; }
    /// <summary>Index of the ALSA control</summary>
    public uint MixerIndex { get; init; }
    /// <summary>Shared or exclusive access</summary>
    public Access Access { get; init; } = Access.Shared;
    /// <summary>Who applies the volume</summary>
    public VolumeMode Volume { get; init; }
    /// <summary>The PCM format the output opens in; null tries the backend's order</summary>
    public PcmFormat? PcmFormat { get; init; }
    /// <summary>The DSD storage of <c>-D</c>; null when the output carries no DSD</summary>
    public DsdFormat? DsdFormat { get; init; }
    /// <summary>Real-time priority of the ALSA output thread; 0 is 45</summary>
    public uint Priority { get; init; }
    /// <summary>ALSA buffer in frames, or 0</summary>
    public ulong AlsaBufferFrames { get; init; }
    /// <summary>ALSA buffer in ms; with <see cref="AlsaBufferFrames"/> 0, 0 is 40 ms</summary>
    public uint AlsaBufferMs { get; init; }
    /// <summary>ALSA period in frames, or 0</summary>
    public ulong AlsaPeriodFrames { get; init; }
    /// <summary>ALSA periods per buffer; with <see cref="AlsaPeriodFrames"/> 0, 0 is 4</summary>
    public uint AlsaPeriodCount { get; init; }
    /// <summary>ALSA transfer method</summary>
    public AlsaIo AlsaIo { get; init; }
    /// <summary>ALSA open workarounds</summary>
    public AlsaFlags AlsaFlags { get; init; }
    /// <summary>OSS buffer in ms, as four fragments; 0 is 40 ms</summary>
    public uint OssBufferMs { get; init; }
    /// <summary>WASAPI latency over one device period, or ASIO latency, in ms; 0 for the default</summary>
    public uint LatencyMs { get; init; }
    /// <summary>A USB DAC of Android plays a test file: its hardware volume starts from the lowest step,
    /// and the close of its driver puts its playback path back as found</summary>
    public bool AndroidTestFile { get; init; }
}

/// <summary>An output device as <c>-l</c> prints it and <c>-o</c> resolves it</summary>
/// <param name="Backend">The backend of the device</param>
/// <param name="Id">What <c>-o</c> takes as the full ID</param>
/// <param name="Name">The name the system shows</param>
/// <param name="Description">The description of the backend, when it has one</param>
public sealed record Device(Backend Backend, string Id, string Name, string? Description);

/// <summary>A volume control: an ALSA control with its index, or a WASAPI endpoint with its ID</summary>
/// <param name="Name">The name of the control or endpoint</param>
/// <param name="Id">The endpoint ID, null for an ALSA control</param>
/// <param name="Index">The index of the ALSA control</param>
public sealed record MixerControl(string Name, string? Id, uint Index);

/// <summary>A sample, word or carrier a device takes, and at which rates</summary>
/// <param name="Kind">What <paramref name="Format"/> and <paramref name="Rates"/> are</param>
/// <param name="Format">A <see cref="PcmFormat"/>, or a <see cref="DsdWord"/> for native DSD</param>
/// <param name="Access">The access the support holds for</param>
/// <param name="Rates">Rates in Hz, or DSD bit rates per channel, ascending</param>
/// <param name="RangeMinHz">The lowest rate a PCM support declares, 0 when none</param>
/// <param name="RangeMaxHz">The highest rate a PCM support declares, 0 when none</param>
public sealed record Support(
    SupportKind Kind, uint Format, Access Access, IReadOnlyList<uint> Rates, uint RangeMinHz, uint RangeMaxHz);

/// <summary>What a device reports about itself, read without keeping it open</summary>
/// <param name="Id">The device the backend resolved, when the configuration names the default</param>
/// <param name="Name">The name the system shows</param>
/// <param name="Supports">What the device takes</param>
/// <param name="HardwareVolume">Whether the device has the control that <see cref="VolumeMode.Hardware"/>
/// with this configuration drives</param>
/// <param name="HardwareVolumeMinDb">The lowest level in dB of the hardware volume control of an Android USB
/// DAC that declares its range, and null otherwise: <paramref name="HardwareVolume"/> can be true with no
/// range</param>
/// <param name="HardwareVolumeMaxDb">The highest level in dB of the hardware volume control of an Android USB
/// DAC that declares its range, and null otherwise</param>
public sealed record DeviceQuery(
    string? Id, string? Name, IReadOnlyList<Support> Supports, bool HardwareVolume, double? HardwareVolumeMinDb,
    double? HardwareVolumeMaxDb);

/// <summary>What <see cref="NativeOutput.Open"/> asks for</summary>
/// <param name="Rate">Frames per second: the PCM rate, the DoP carrier or the native DSD frame rate</param>
/// <param name="Kind">PCM or DSD</param>
/// <param name="Format">A <see cref="PcmFormat"/> (0 tries the backend's order) or a
/// <see cref="DsdFormat"/></param>
/// <param name="RingFrames">The ring capacity in frames; 0 makes it as deep as the device buffer</param>
public readonly record struct OutputRequest(uint Rate, SampleKind Kind, uint Format, ulong RingFrames);

/// <summary>What an open applied. The latency is the one the device reports beyond its buffer at
/// the open; <see cref="Output.State"/> reports it as it changes. CoreAudio counts it in seconds,
/// ASIO in frames of the ring; with ALSA, OSS and WASAPI the seconds are null and the frames 0.</summary>
/// <param name="Id">The identity of the output in its events</param>
/// <param name="BufferFrames">Frames the device queues; ASIO: four driver buffers</param>
/// <param name="PeriodFrames">Frames of one device period; ASIO: one driver buffer</param>
/// <param name="Kind">PCM or DSD</param>
/// <param name="Format">The <see cref="PcmFormat"/> or <see cref="DsdFormat"/> the ring holds</param>
/// <param name="FrameBytes">Bytes of one stereo frame in the ring</param>
/// <param name="Access">Shared or exclusive</param>
/// <param name="Direct">The opened device is the hardware itself; false when that is not known</param>
/// <param name="PhysicalRate">Rate of the hardware, 0 when unknown</param>
/// <param name="HardwareVolume"><see cref="Output.SetVolume"/> drives a control of the device</param>
/// <param name="LatencySeconds">CoreAudio: the output latency in seconds, null while the device
/// reports no valid one</param>
/// <param name="LatencyFrames">ASIO: the output latency the driver reports, in frames of the ring</param>
public sealed record OpenedOutput(
    ulong Id, ulong BufferFrames, ulong PeriodFrames, SampleKind Kind, uint Format, uint FrameBytes,
    Access Access, bool Direct, uint PhysicalRate, bool HardwareVolume, double? LatencySeconds,
    uint LatencyFrames);

/// <summary>The position of an open output, in device frames since the open or the last flush,
/// the silence the library wrote included, except the one that primes the buffers of an ASIO
/// driver, and the latency the device reports now, as in <see cref="OpenedOutput"/>: a CoreAudio
/// latency, once known, changes only to another valid one</summary>
/// <param name="Presented">Frames presented, null when unknown</param>
/// <param name="Delay">Frames between the frame the audio thread takes and its presentation</param>
/// <param name="TimeNs">When <paramref name="Presented"/> was taken, on <see cref="NativeOutput.NowNs"/></param>
/// <param name="Silence">Frames of silence the library wrote because the ring was empty</param>
/// <param name="SilencePresented">Frames of that silence among the presented ones</param>
/// <param name="Underruns">Times the ring ran empty while the output was playing, and on Android the device
/// ran dry</param>
/// <param name="Lost"><see cref="OutputStatus.Ok"/>, or the code that lost the output:
/// <see cref="OutputStatus.Lost"/> when a reopen can recover it</param>
/// <param name="Measured"><paramref name="Presented"/> comes from the device clock</param>
/// <param name="LatencySeconds">CoreAudio: the output latency in seconds, null while the device
/// reports no valid one</param>
/// <param name="LatencyFrames">ASIO: the output latency the driver reports, in frames of the ring</param>
public readonly record struct OutputState(
    ulong? Presented, ulong Delay, ulong TimeNs, ulong Silence, ulong SilencePresented, ulong Underruns,
    OutputStatus Lost, bool Measured, double? LatencySeconds, uint LatencyFrames);

/// <summary>The level a hardware volume control holds</summary>
/// <param name="Kind">What the values count</param>
/// <param name="Left">Left channel; <see cref="int.MinValue"/> is minus infinity in dB</param>
/// <param name="Right">Right channel</param>
/// <param name="Minimum">The lowest step, for <see cref="LevelKind.Steps"/></param>
/// <param name="Maximum">The highest step, for <see cref="LevelKind.Steps"/></param>
/// <param name="Muted">The control is muted</param>
public readonly record struct HardwareLevel(LevelKind Kind, int Left, int Right, int Minimum, int Maximum, bool Muted)
{
    /// <summary>The level of a <c>lux_level</c></summary>
    /// <param name="level">The level as the library reports it</param>
    /// <returns>The level</returns>
    internal static HardwareLevel From(in Native.Level level)
    {
        return new HardwareLevel((LevelKind)level.Kind, level.Left, level.Right, level.Minimum, level.Maximum, level.Muted != 0)
        {
            Refused = level.Refused != 0,
        };
    }

    /// <summary>The device rejected the write of <see cref="Output.SetVolume"/>: the control stays at a
    /// level of its own</summary>
    public bool Refused { get; init; }
}

/// <summary>A level a control holds, with the gains the player adopts for it (16.16, at most
/// it) and the range of the control: the device scale a player maps its neutral volume onto,
/// linear in dB from <see cref="MinimumCentiDb"/> at neutral 0 to <see cref="MaximumCentiDb"/> at
/// neutral 100</summary>
/// <param name="Level">The level</param>
/// <param name="LeftGain">Left gain in 16.16</param>
/// <param name="RightGain">Right gain in 16.16</param>
/// <param name="MinimumCentiDb">The bottom of the range in hundredths of a dB, at least -9600: the
/// lowest level a 16.16 gain tells apart from mute</param>
/// <param name="MaximumCentiDb">The top of the range in hundredths of a dB, at most 0</param>
public readonly record struct FollowedVolume(
    HardwareLevel Level, int LeftGain, int RightGain, int MinimumCentiDb, int MaximumCentiDb)
{
    /// <summary>The followed level of a <c>lux_volume</c></summary>
    /// <param name="volume">The level as the library reports it</param>
    /// <returns>The level and what the player adopts for it</returns>
    internal static FollowedVolume From(in Native.Volume volume)
    {
        return new FollowedVolume(HardwareLevel.From(volume.Level), volume.LeftGain, volume.RightGain,
            volume.MinimumCentiDb, volume.MaximumCentiDb);
    }
}

/// <summary>An event of the library, delivered on its service thread</summary>
public abstract record OutputEvent;

/// <summary>An output stopped on a failure</summary>
/// <param name="Output">The <see cref="OpenedOutput.Id"/> of the output</param>
/// <param name="Status">Why</param>
/// <param name="Message">What to tell the user</param>
public sealed record OutputLost(ulong Output, OutputStatus Status, string Message) : OutputEvent;

/// <summary>A control took a level outside the player</summary>
/// <param name="Volume">The level and what the player adopts for it</param>
public sealed record VolumeChanged(FollowedVolume Volume) : OutputEvent;

/// <summary>A log line of the library</summary>
/// <param name="Level">Its level</param>
/// <param name="Time">The wall clock when it was written</param>
/// <param name="Function">The function that logged</param>
/// <param name="Line">The line that logged</param>
/// <param name="Message">The text</param>
public sealed record LogLine(LogLevel Level, DateTimeOffset Time, string Function, uint Line, string Message) : OutputEvent;
