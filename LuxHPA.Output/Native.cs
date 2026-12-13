using System.Runtime.InteropServices;
using System.Text;

namespace LuxHPA.Output;

/// <summary>The C interface of <c>include/luxoutput.h</c></summary>
internal static unsafe partial class Native
{
    #region Constants

    /// <summary>The name of the native library</summary>
    internal const string LIBRARY = "luxoutput";

    /// <summary>The interface version this binding was written for</summary>
    internal const uint ABI_VERSION = 9;

    /// <summary>The <c>LUX_EVENT_LOST</c> kind of a <see cref="Event"/>: an output stopped on a failure</summary>
    internal const uint EVENT_LOST = 1;

    /// <summary>The <c>LUX_EVENT_VOLUME</c> kind of a <see cref="Event"/>: a control took a level outside the player</summary>
    internal const uint EVENT_VOLUME = 2;

    /// <summary>The <c>LUX_EVENT_LOG</c> kind of a <see cref="Event"/>: a log line of the library</summary>
    internal const uint EVENT_LOG = 3;

    #endregion

    #region Internal methods

    /// <summary>The interface version the library implements</summary>
    /// <returns>The version</returns>
    [LibraryImport(LIBRARY, EntryPoint = "lux_abi_version")]
    internal static partial uint LuxAbiVersion();

    /// <summary>The backends of this build, as bits (1 &lt;&lt; backend)</summary>
    /// <returns>The backend bits</returns>
    [LibraryImport(LIBRARY, EntryPoint = "lux_backends")]
    internal static partial uint LuxBackends();

    /// <summary>Nanoseconds on the monotonic clock of the positions</summary>
    /// <remarks>A read of the monotonic clock: short, never blocking and never calling back, so it runs without the
    /// transition of the garbage collector</remarks>
    /// <returns>The nanoseconds</returns>
    [LibraryImport(LIBRARY, EntryPoint = "lux_now_ns")]
    [SuppressGCTransition]
    internal static partial ulong LuxNowNs();

    /// <summary>Copies the reason of the last failure on this thread into <paramref name="message"/>, truncated to <paramref name="capacity"/>, and its native code into <paramref name="native"/></summary>
    /// <param name="message">Buffer of the message, or null to read only its length</param>
    /// <param name="capacity">Bytes of <paramref name="message"/></param>
    /// <param name="native">Receives the native code of the failure</param>
    /// <returns>The length of the whole message in bytes</returns>
    [LibraryImport(LIBRARY, EntryPoint = "lux_last_error")]
    internal static partial nuint LuxLastError(byte* message, nuint capacity, int* native);

    /// <summary>Installs the event callback, or none with null, with the log lines up to <paramref name="level"/></summary>
    /// <param name="callback">The callback, or null for none</param>
    /// <param name="context">The context the callback receives</param>
    /// <param name="level">The most verbose log level delivered</param>
    [LibraryImport(LIBRARY, EntryPoint = "lux_set_event_callback")]
    internal static partial void LuxSetEventCallback(
        delegate* unmanaged[Cdecl]<void*, Event*, void> callback, void* context, uint level);

    /// <summary>Calls <paramref name="callback"/> once per output device of this build, in the order <c>-l</c> numbers them</summary>
    /// <param name="callback">Called once per device</param>
    /// <param name="context">The context the callback receives</param>
    /// <returns><c>LUX_OK</c>, or the <c>LUX_ERR_*</c> code of the failure</returns>
    [LibraryImport(LIBRARY, EntryPoint = "lux_devices")]
    internal static partial int LuxDevices(
        delegate* unmanaged[Cdecl]<void*, uint, byte*, byte*, byte*, void> callback, void* context);

    /// <summary>Calls <paramref name="callback"/> once per volume control of the device of <paramref name="config"/></summary>
    /// <param name="config">The device and the backend parameters</param>
    /// <param name="callback">Called once per control</param>
    /// <param name="context">The context the callback receives</param>
    /// <returns><c>LUX_OK</c>, or the <c>LUX_ERR_*</c> code of the failure</returns>
    [LibraryImport(LIBRARY, EntryPoint = "lux_mixers")]
    internal static partial int LuxMixers(
        Config* config, delegate* unmanaged[Cdecl]<void*, byte*, byte*, uint, void> callback, void* context);

    /// <summary>Reads what the device of <paramref name="config"/> takes, without keeping it open, and calls <paramref name="callback"/> once</summary>
    /// <param name="config">The device and the backend parameters</param>
    /// <param name="callback">Called once with what the device takes</param>
    /// <param name="context">The context the callback receives</param>
    /// <returns><c>LUX_OK</c>, or the <c>LUX_ERR_*</c> code of the failure</returns>
    [LibraryImport(LIBRARY, EntryPoint = "lux_query")]
    internal static partial int LuxQuery(
        Config* config,
        delegate* unmanaged[Cdecl]<void*, byte*, byte*, Support*, nuint, uint, double, double, void> callback,
        void* context);

    /// <summary>Opens the device of <paramref name="config"/> exactly as <paramref name="request"/> asks, or refuses</summary>
    /// <param name="config">The device and the backend parameters</param>
    /// <param name="request">The rate, the representation and the ring</param>
    /// <param name="output">Receives the open <c>lux_output</c></param>
    /// <param name="opened">Receives what the open applied</param>
    /// <returns><c>LUX_OK</c>, or the <c>LUX_ERR_*</c> code of the failure</returns>
    [LibraryImport(LIBRARY, EntryPoint = "lux_open")]
    internal static partial int LuxOpen(Config* config, Request* request, nint* output, Opened* opened);

    /// <summary>Describes the ring of an open output</summary>
    /// <param name="output">The open output</param>
    /// <param name="ring">Receives the ring</param>
    /// <returns><c>LUX_OK</c>, or the <c>LUX_ERR_*</c> code of the failure</returns>
    [LibraryImport(LIBRARY, EntryPoint = "lux_ring")]
    internal static partial int LuxRing(OutputHandle output, RingInfo* ring);

    /// <summary>Reads the position and the counters of an open output</summary>
    /// <param name="output">The open output</param>
    /// <param name="state">Receives the position and the counters</param>
    /// <returns><c>LUX_OK</c>, or the <c>LUX_ERR_*</c> code of the failure</returns>
    [LibraryImport(LIBRARY, EntryPoint = "lux_status")]
    internal static partial int LuxStatus(OutputHandle output, State* state);

    /// <summary><c>LUX_OK</c> while the output has not been lost, then the failure that lost it</summary>
    /// <param name="output">The open output</param>
    /// <returns><c>LUX_OK</c>, or the <c>LUX_ERR_*</c> code of the failure</returns>
    [LibraryImport(LIBRARY, EntryPoint = "lux_lost")]
    internal static partial int LuxLost(OutputHandle output);

    /// <summary>Drops the frames the device has not taken yet</summary>
    /// <param name="output">The open output</param>
    /// <returns><c>LUX_OK</c>, or the <c>LUX_ERR_*</c> code of the failure</returns>
    [LibraryImport(LIBRARY, EntryPoint = "lux_flush")]
    internal static partial int LuxFlush(OutputHandle output);

    /// <summary>Asks the device once whether what the ring holds has left it as a format change needs</summary>
    /// <param name="output">The open output</param>
    /// <param name="drained">Set to 1 when the output has drained, 0 when not yet</param>
    /// <returns><c>LUX_OK</c>, or the <c>LUX_ERR_*</c> code of the failure</returns>
    [LibraryImport(LIBRARY, EntryPoint = "lux_drained")]
    internal static partial int LuxDrained(OutputHandle output, uint* drained);

    /// <summary>Sets whether the player plays: an empty ring counts as an underrun only while it does</summary>
    /// <param name="output">The open output</param>
    /// <param name="playing">1 while the player plays, 0 otherwise</param>
    /// <returns><c>LUX_OK</c>, or the <c>LUX_ERR_*</c> code of the failure</returns>
    [LibraryImport(LIBRARY, EntryPoint = "lux_set_playing")]
    internal static partial int LuxSetPlaying(OutputHandle output, uint playing);

    /// <summary>Sets the hardware volume, gains in 16.16, and reads the level back</summary>
    /// <param name="output">The open output</param>
    /// <param name="leftGain">Left gain in 16.16</param>
    /// <param name="rightGain">Right gain in 16.16</param>
    /// <param name="level">Receives the level the control holds</param>
    /// <returns><c>LUX_OK</c>, or the <c>LUX_ERR_*</c> code of the failure</returns>
    [LibraryImport(LIBRARY, EntryPoint = "lux_set_volume")]
    internal static partial int LuxSetVolume(OutputHandle output, int leftGain, int rightGain, Level* level);

    /// <summary>Reads the level the control holds now, which becomes the baseline of the changes followed</summary>
    /// <param name="output">The open output</param>
    /// <param name="volume">Receives the level and what the player adopts for it</param>
    /// <returns><c>LUX_OK</c>, or the <c>LUX_ERR_*</c> code of the failure</returns>
    [LibraryImport(LIBRARY, EntryPoint = "lux_read_volume")]
    internal static partial int LuxReadVolume(OutputHandle output, Volume* volume);

    /// <summary>Reads the level the ALSA <c>-V</c> control holds now, with no output open</summary>
    /// <param name="volume">Receives the level and what the player adopts for it</param>
    /// <returns><c>LUX_OK</c>, or the <c>LUX_ERR_*</c> code of the failure</returns>
    [LibraryImport(LIBRARY, EntryPoint = "lux_device_volume")]
    internal static partial int LuxDeviceVolume(Volume* volume);

    /// <summary>Mutes or unmutes the DAC of an Android USB output that plays a test file</summary>
    /// <param name="output">The open output</param>
    /// <param name="muted">1 mutes the DAC, 0 unmutes it</param>
    /// <returns><c>LUX_OK</c>, or the <c>LUX_ERR_*</c> code of the failure</returns>
    [LibraryImport(LIBRARY, EntryPoint = "lux_android_set_mute")]
    internal static partial int LuxAndroidSetMute(OutputHandle output, uint muted);

    /// <summary>Sets the hardware volume of the DAC of an Android USB output that plays a test file, in dB</summary>
    /// <param name="output">The open output</param>
    /// <param name="db">The level, in dB</param>
    /// <returns><c>LUX_OK</c>, or the <c>LUX_ERR_*</c> code of the failure</returns>
    [LibraryImport(LIBRARY, EntryPoint = "lux_android_set_volume_db")]
    internal static partial int LuxAndroidSetVolumeDb(OutputHandle output, double db);

    /// <summary>Replies with what the open driver of an output granted, as JSON</summary>
    /// <param name="output">The open output</param>
    /// <param name="callback">Called with the JSON text</param>
    /// <param name="context">The context the callback receives</param>
    /// <returns><c>LUX_OK</c>, or the <c>LUX_ERR_*</c> code of the failure</returns>
    [LibraryImport(LIBRARY, EntryPoint = "lux_android_verify")]
    internal static partial int LuxAndroidVerify(
        OutputHandle output, delegate* unmanaged[Cdecl]<void*, byte*, void> callback, void* context);

    /// <summary>Starts the Android drivers on <paramref name="callbacks"/></summary>
    /// <param name="callbacks">The callback table, valid for the life of the process</param>
    /// <returns><c>LUX_OK</c>, or the <c>LUX_ERR_*</c> code of the failure</returns>
    [LibraryImport(LIBRARY, EntryPoint = "lux_android_init")]
    internal static partial int LuxAndroidInit(AndroidCallbacks* callbacks);

    /// <summary>Replies with the outputs and the drivers that play on each, as JSON</summary>
    /// <param name="callback">Called with the JSON text</param>
    /// <param name="context">The context the callback receives</param>
    /// <returns><c>LUX_OK</c>, or the <c>LUX_ERR_*</c> code of the failure</returns>
    [LibraryImport(LIBRARY, EntryPoint = "lux_android_outputs")]
    internal static partial int LuxAndroidOutputs(delegate* unmanaged[Cdecl]<void*, byte*, void> callback, void* context);

    /// <summary>Replies with the specifications of an output, as JSON sections</summary>
    /// <param name="outputId">The id of the output</param>
    /// <param name="callback">Called with the JSON text</param>
    /// <param name="context">The context the callback receives</param>
    /// <returns><c>LUX_OK</c>, or the <c>LUX_ERR_*</c> code of the failure</returns>
    [LibraryImport(LIBRARY, EntryPoint = "lux_android_specs", StringMarshalling = StringMarshalling.Utf8)]
    internal static partial int LuxAndroidSpecs(
        string outputId, delegate* unmanaged[Cdecl]<void*, byte*, void> callback, void* context);

    /// <summary>Applies a JSON configuration of the Android drivers</summary>
    /// <param name="json">The configuration, as JSON</param>
    /// <returns><c>LUX_OK</c>, or the <c>LUX_ERR_*</c> code of the failure</returns>
    [LibraryImport(LIBRARY, EntryPoint = "lux_android_configure", StringMarshalling = StringMarshalling.Utf8)]
    internal static partial int LuxAndroidConfigure(string json);

    /// <summary>Asks the user for the permission a USB output needs</summary>
    /// <param name="outputId">The id of the output</param>
    /// <returns><c>LUX_OK</c>, or the <c>LUX_ERR_*</c> code of the failure</returns>
    [LibraryImport(LIBRARY, EntryPoint = "lux_android_request_permission", StringMarshalling = StringMarshalling.Utf8)]
    internal static partial int LuxAndroidRequestPermission(string outputId);

    /// <summary>Writes the whole state of the drivers to the log</summary>
    /// <returns><c>LUX_OK</c>, or the <c>LUX_ERR_*</c> code of the failure</returns>
    [LibraryImport(LIBRARY, EntryPoint = "lux_android_dump")]
    internal static partial int LuxAndroidDump();

    /// <summary>Replies with the version and the build of the library</summary>
    /// <param name="callback">Called with the text</param>
    /// <param name="context">The context the callback receives</param>
    /// <returns><c>LUX_OK</c>, or the <c>LUX_ERR_*</c> code of the failure</returns>
    [LibraryImport(LIBRARY, EntryPoint = "lux_android_version")]
    internal static partial int LuxAndroidVersion(delegate* unmanaged[Cdecl]<void*, byte*, void> callback, void* context);

    /// <summary>Creates a stereo Opus decoder at 48 kHz, on Android only</summary>
    /// <param name="decoder">Receives the <c>lux_opus</c></param>
    /// <returns><c>LUX_OK</c>, or the <c>LUX_ERR_*</c> code of the failure</returns>
    [LibraryImport(LIBRARY, EntryPoint = "lux_opus_create")]
    internal static partial int LuxOpusCreate(nint* decoder);

    /// <summary>Decodes one Opus packet into interleaved float</summary>
    /// <param name="decoder">The decoder</param>
    /// <param name="packet">The packet</param>
    /// <param name="length">The bytes of the packet</param>
    /// <param name="pcm">Receives the frames</param>
    /// <param name="capacity">The frames <paramref name="pcm"/> holds</param>
    /// <param name="frames">Receives the frames decoded</param>
    /// <returns><c>LUX_OK</c>, or the <c>LUX_ERR_*</c> code of the failure</returns>
    [LibraryImport(LIBRARY, EntryPoint = "lux_opus_decode")]
    internal static partial int LuxOpusDecode(OpusHandle decoder, byte* packet, nuint length, float* pcm, uint capacity, uint* frames);

    /// <summary>Returns an Opus decoder to the start of a stream</summary>
    /// <param name="decoder">The decoder</param>
    /// <returns><c>LUX_OK</c>, or the <c>LUX_ERR_*</c> code of the failure</returns>
    [LibraryImport(LIBRARY, EntryPoint = "lux_opus_reset")]
    internal static partial int LuxOpusReset(OpusHandle decoder);

    /// <summary>Destroys an Opus decoder</summary>
    /// <param name="decoder">The <c>lux_opus</c> to destroy</param>
    [LibraryImport(LIBRARY, EntryPoint = "lux_opus_destroy")]
    internal static partial void LuxOpusDestroy(nint decoder);

    /// <summary>Stops the audio thread and closes the device</summary>
    /// <param name="output">The <c>lux_output</c> to close</param>
    [LibraryImport(LIBRARY, EntryPoint = "lux_close")]
    internal static partial void LuxClose(nint output);

    /// <summary>Sets <paramref name="duplicate"/> to a new descriptor of the open file description of <paramref name="fd"/>, closed on exec</summary>
    /// <param name="fd">An open Unix descriptor</param>
    /// <param name="duplicate">Receives the new descriptor</param>
    /// <returns><c>LUX_OK</c>, or the <c>LUX_ERR_*</c> code of the failure</returns>
    [LibraryImport(LIBRARY, EntryPoint = "lux_fd_duplicate")]
    internal static partial int LuxFdDuplicate(int fd, int* duplicate);

    /// <summary>Sets <paramref name="pipeOrSocket"/> to 1 when <paramref name="fd"/> is a pipe (FIFO) or a socket</summary>
    /// <param name="fd">An open Unix descriptor</param>
    /// <param name="pipeOrSocket">Set to 1 for a pipe or a socket, 0 otherwise</param>
    /// <returns><c>LUX_OK</c>, or the <c>LUX_ERR_*</c> code of the failure</returns>
    [LibraryImport(LIBRARY, EntryPoint = "lux_fd_is_pipe_or_socket")]
    internal static partial int LuxFdIsPipeOrSocket(int fd, uint* pipeOrSocket);

    /// <summary>Sets or clears <c>O_NONBLOCK</c> on <paramref name="fd"/> and stores whether it was set before the call</summary>
    /// <param name="fd">An open Unix descriptor</param>
    /// <param name="nonblocking">1 sets the flag, 0 clears it</param>
    /// <param name="previous">Set to 1 when the flag was set before the call</param>
    /// <returns><c>LUX_OK</c>, or the <c>LUX_ERR_*</c> code of the failure</returns>
    [LibraryImport(LIBRARY, EntryPoint = "lux_fd_set_nonblocking")]
    internal static partial int LuxFdSetNonblocking(int fd, uint nonblocking, uint* previous);

    /// <summary>Throws the failure of the last call on this thread when <paramref name="status"/> is
    /// not <see cref="OutputStatus.Ok"/></summary>
    /// <param name="status">The <c>lux_status</c> the call returned</param>
    /// <exception cref="OutputException">The call failed, with the reason the library gives</exception>
    internal static void Check(int status)
    {
        int nativeCode;
        nuint length;
        byte[] utf8;

        if (status == (int)OutputStatus.Ok)
            return;

        length = LuxLastError(null, 0, &nativeCode);
        utf8 = new byte[(int)length + 1];
        fixed (byte* message = utf8)
            LuxLastError(message, (nuint)utf8.Length, &nativeCode);
        throw new OutputException((OutputStatus)status, nativeCode, Encoding.UTF8.GetString(utf8, 0, (int)length));
    }

    #endregion

    #region Nested classes

    /// <summary>The <c>lux_config</c> of the C interface</summary>
    [StructLayout(LayoutKind.Sequential)]
    internal struct Config
    {
        /// <summary>Full device ID as <c>lux_devices</c> lists it, null or empty for the default</summary>
        public byte* Device;
        /// <summary>ALSA control of <c>-V</c>; with ASIO, the WASAPI endpoint of the DAC</summary>
        public byte* Mixer;
        /// <summary>ALSA buffer in frames, or 0</summary>
        public ulong AlsaBufferFrames;
        /// <summary>ALSA period in frames, or 0</summary>
        public ulong AlsaPeriodFrames;
        /// <summary>A <see cref="global::LuxHPA.Output.Backend"/></summary>
        public uint Backend;
        /// <summary>An <see cref="global::LuxHPA.Output.Access"/></summary>
        public uint Access;
        /// <summary>A <see cref="VolumeMode"/></summary>
        public uint Volume;
        /// <summary>The <see cref="global::LuxHPA.Output.PcmFormat"/> the PCM opens in; 0 tries the backend's order</summary>
        public uint PcmFormat;
        /// <summary>The <see cref="global::LuxHPA.Output.DsdFormat"/> of <c>-D</c>; 0 when the output carries no DSD</summary>
        public uint DsdFormat;
        /// <summary>Real-time priority of the ALSA output thread; 0 is 45</summary>
        public uint Priority;
        /// <summary>ALSA buffer in ms</summary>
        public uint AlsaBufferMs;
        /// <summary>ALSA periods per buffer</summary>
        public uint AlsaPeriodCount;
        /// <summary>An <see cref="global::LuxHPA.Output.AlsaIo"/></summary>
        public uint AlsaIo;
        /// <summary>The <see cref="global::LuxHPA.Output.AlsaFlags"/> workarounds</summary>
        public uint AlsaFlags;
        /// <summary>Index of the ALSA control</summary>
        public uint MixerIndex;
        /// <summary>OSS buffer in ms, as four fragments</summary>
        public uint OssBufferMs;
        /// <summary>WASAPI latency over one device period, or ASIO latency, in ms</summary>
        public uint LatencyMs;
        /// <summary>1 when a USB DAC of Android plays a test file</summary>
        public uint AndroidTestFile;
    }

    /// <summary>The <c>lux_request</c> of the C interface</summary>
    [StructLayout(LayoutKind.Sequential)]
    internal struct Request
    {
        /// <summary>Ring capacity in frames; 0 makes it as deep as the device buffer</summary>
        public ulong RingFrames;
        /// <summary>Frames per second</summary>
        public uint Rate;
        /// <summary>A <see cref="SampleKind"/></summary>
        public uint Kind;
        /// <summary>A <see cref="global::LuxHPA.Output.PcmFormat"/> or <see cref="global::LuxHPA.Output.DsdFormat"/></summary>
        public uint Format;
        /// <summary>Reserved, 0</summary>
        public uint Reserved;
    }

    /// <summary>The <c>lux_opened</c> of the C interface</summary>
    [StructLayout(LayoutKind.Sequential)]
    internal struct Opened
    {
        /// <summary>The identity of the output in its events</summary>
        public ulong Id;
        /// <summary>Frames the device queues</summary>
        public ulong BufferFrames;
        /// <summary>Frames of one device period</summary>
        public ulong PeriodFrames;
        /// <summary>CoreAudio: output latency in seconds, valid when <see cref="LatencyKnown"/> is 1</summary>
        public double LatencySeconds;
        /// <summary>A <see cref="SampleKind"/></summary>
        public uint Kind;
        /// <summary>The <see cref="global::LuxHPA.Output.PcmFormat"/> or <see cref="global::LuxHPA.Output.DsdFormat"/> the ring holds</summary>
        public uint Format;
        /// <summary>Bytes of one stereo frame in the ring</summary>
        public uint FrameBytes;
        /// <summary>An <see cref="global::LuxHPA.Output.Access"/></summary>
        public uint Access;
        /// <summary>1 when the opened device is the hardware itself</summary>
        public uint Direct;
        /// <summary>Rate of the hardware, 0 when unknown</summary>
        public uint PhysicalRate;
        /// <summary>1 when <c>lux_set_volume</c> drives a control of the device</summary>
        public uint HardwareVolume;
        /// <summary>ASIO: output latency the driver reports, in frames of the ring</summary>
        public uint LatencyFrames;
        /// <summary>CoreAudio: 1 when the device reports a valid latency</summary>
        public uint LatencyKnown;
        /// <summary>Reserved</summary>
        public uint Reserved;
    }

    /// <summary>The <c>lux_ring_info</c> of the C interface</summary>
    [StructLayout(LayoutKind.Sequential)]
    internal struct RingInfo
    {
        /// <summary>The first byte of the ring</summary>
        public byte* Data;
        /// <summary>Frames the ring holds</summary>
        public ulong Capacity;
        /// <summary>Frames the application wrote in total</summary>
        public ulong* Write;
        /// <summary>Frames the audio thread took in total</summary>
        public ulong* Read;
        /// <summary>Bytes of one stereo frame</summary>
        public uint FrameBytes;
        /// <summary>Reserved</summary>
        public uint Reserved;
    }

    /// <summary>The <c>lux_state</c> of the C interface</summary>
    [StructLayout(LayoutKind.Sequential)]
    internal struct State
    {
        /// <summary>Frames presented, valid when <see cref="Known"/> is 1</summary>
        public ulong Presented;
        /// <summary>Frames between the frame the audio thread takes and its presentation</summary>
        public ulong Delay;
        /// <summary>When <see cref="Presented"/> was taken, on <c>lux_now_ns</c></summary>
        public ulong TimeNs;
        /// <summary>Frames of silence the library wrote because the ring was empty</summary>
        public ulong Silence;
        /// <summary>Frames of that silence among the presented ones</summary>
        public ulong SilencePresented;
        /// <summary>Times the ring ran empty while the output was playing</summary>
        public ulong Underruns;
        /// <summary>CoreAudio: output latency in seconds, valid when <see cref="LatencyKnown"/> is 1</summary>
        public double LatencySeconds;
        /// <summary><c>LUX_OK</c>, or the <c>LUX_ERR_*</c> code that lost the output</summary>
        public int Lost;
        /// <summary>1 when <see cref="Presented"/> is known</summary>
        public uint Known;
        /// <summary>1 when <see cref="Presented"/> comes from the device clock</summary>
        public uint Measured;
        /// <summary>ASIO: output latency the driver reports, in frames of the ring</summary>
        public uint LatencyFrames;
        /// <summary>CoreAudio: 1 when the device reports a valid latency</summary>
        public uint LatencyKnown;
        /// <summary>Reserved</summary>
        public uint Reserved;
    }

    /// <summary>The <c>lux_level</c> of the C interface</summary>
    [StructLayout(LayoutKind.Sequential)]
    internal struct Level
    {
        /// <summary>A <see cref="LevelKind"/></summary>
        public uint Kind;
        /// <summary>Left channel</summary>
        public int Left;
        /// <summary>Right channel</summary>
        public int Right;
        /// <summary>The lowest step</summary>
        public int Minimum;
        /// <summary>The highest step</summary>
        public int Maximum;
        /// <summary>1 when the control is muted</summary>
        public uint Muted;
    }

    /// <summary>The <c>lux_volume</c> of the C interface</summary>
    [StructLayout(LayoutKind.Sequential)]
    internal struct Volume
    {
        /// <summary>The level</summary>
        public Level Level;
        /// <summary>Left gain the player adopts, in 16.16</summary>
        public int LeftGain;
        /// <summary>Right gain the player adopts, in 16.16</summary>
        public int RightGain;
        /// <summary>Neutral 0, in hundredths of a dB</summary>
        public int MinimumCentiDb;
        /// <summary>Neutral 100, in hundredths of a dB</summary>
        public int MaximumCentiDb;
        /// <summary>Reserved</summary>
        public uint Reserved;
    }

    /// <summary>The <c>lux_support</c> of the C interface</summary>
    [StructLayout(LayoutKind.Sequential)]
    internal struct Support
    {
        /// <summary>The rates, ascending</summary>
        public uint* Rates;
        /// <summary>Number of <see cref="Rates"/></summary>
        public uint RateCount;
        /// <summary>A <see cref="SupportKind"/></summary>
        public uint Kind;
        /// <summary>A <see cref="global::LuxHPA.Output.PcmFormat"/>, or a <see cref="DsdWord"/> for native DSD</summary>
        public uint Format;
        /// <summary>An <see cref="global::LuxHPA.Output.Access"/></summary>
        public uint Access;
        /// <summary>The lowest rate a PCM support declares, 0 when none</summary>
        public uint RangeMinHz;
        /// <summary>The highest rate a PCM support declares, 0 when none</summary>
        public uint RangeMaxHz;
    }

    /// <summary>The <c>lux_event</c> of the C interface</summary>
    [StructLayout(LayoutKind.Sequential)]
    internal struct Event
    {
        /// <summary><see cref="EVENT_VOLUME"/>: the level</summary>
        public Volume* Volume;
        /// <summary><see cref="EVENT_LOG"/>: the function that logged</summary>
        public byte* Function;
        /// <summary><see cref="EVENT_LOST"/> and <see cref="EVENT_LOG"/>: the text</summary>
        public byte* Message;
        /// <summary><see cref="EVENT_LOST"/>: the id of the output</summary>
        public ulong Output;
        /// <summary><see cref="EVENT_LOG"/>: wall clock, ns since 1970</summary>
        public long TimeNs;
        /// <summary><see cref="EVENT_LOST"/>, <see cref="EVENT_VOLUME"/> or <see cref="EVENT_LOG"/></summary>
        public uint Kind;
        /// <summary><see cref="EVENT_LOST"/>: why</summary>
        public int Status;
        /// <summary><see cref="EVENT_LOG"/>: a <see cref="LogLevel"/></summary>
        public uint Level;
        /// <summary><see cref="EVENT_LOG"/>: the line that logged</summary>
        public uint Line;
    }

    #endregion
}
