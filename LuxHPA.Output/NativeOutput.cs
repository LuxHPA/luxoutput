// SPDX-FileCopyrightText: 2026 Simone Filippini <info@simonefilippini.it>
// SPDX-License-Identifier: GPL-3.0-or-later

using System.Runtime.CompilerServices;
using System.Runtime.InteropServices;

namespace LuxHPA.Output;

/// <summary>The native output library: the devices and volume controls of this build, what a
/// device takes, the opening of an output and the events of the library</summary>
public static unsafe class NativeOutput
{
    #region Static fields

    /// <summary>The handler of the events, null when none is set</summary>
    private static Action<OutputEvent>? s_events;

    /// <summary>The library implements the interface of this binding</summary>
    private static bool s_checkedAbi;

    #endregion

    #region Public methods

    /// <summary>Sends every event of the library to <paramref name="handler"/>, or none with null,
    /// with the log lines up to <paramref name="level"/>. The handler runs on the service thread of
    /// the library and must not block it.</summary>
    /// <param name="handler">The handler, or null</param>
    /// <param name="level">The most verbose log level delivered</param>
    public static void SetEventHandler(Action<OutputEvent>? handler, LogLevel level)
    {
        RequireAbi();
        s_events = handler;
        Native.LuxSetEventCallback(handler is null ? null : &OnEvent, null, (uint)level);
    }

    /// <summary>Every output device of this build, in the order <c>-l</c> numbers them</summary>
    /// <returns>The devices</returns>
    public static IReadOnlyList<Device> Devices()
    {
        List<Device> devices;
        GCHandle handle;

        RequireAbi();
        devices = new List<Device>();
        handle = GCHandle.Alloc(devices);
        try
        {
            Native.Check(Native.LuxDevices(&OnDevice, (void*)GCHandle.ToIntPtr(handle)));
        }
        finally
        {
            handle.Free();
        }
        return devices;
    }

    /// <summary>The volume controls of the device of <paramref name="config"/>: the ALSA controls of
    /// a control device, or with ASIO the WASAPI endpoints with a hardware volume</summary>
    /// <param name="config">The device</param>
    /// <returns>The controls</returns>
    public static IReadOnlyList<MixerControl> Mixers(OutputConfig config)
    {
        List<MixerControl> mixers;
        GCHandle handle;
        Native.Config luxConfig;

        RequireAbi();
        mixers = new List<MixerControl>();
        handle = GCHandle.Alloc(mixers);
        try
        {
            using NativeConfig nativeConfig = new NativeConfig(config);
            luxConfig = nativeConfig.Value;
            Native.Check(Native.LuxMixers(&luxConfig, &OnMixer, (void*)GCHandle.ToIntPtr(handle)));
        }
        finally
        {
            handle.Free();
        }
        return mixers;
    }

    /// <summary>What the device of <paramref name="config"/> takes, read without keeping it open</summary>
    /// <param name="config">The device</param>
    /// <returns>What the device reports</returns>
    public static DeviceQuery Query(OutputConfig config)
    {
        StrongBox<DeviceQuery?> answer;
        GCHandle handle;
        Native.Config luxConfig;

        RequireAbi();
        answer = new StrongBox<DeviceQuery?>();
        handle = GCHandle.Alloc(answer);
        try
        {
            using NativeConfig nativeConfig = new NativeConfig(config);
            luxConfig = nativeConfig.Value;
            Native.Check(Native.LuxQuery(&luxConfig, &OnQuery, (void*)GCHandle.ToIntPtr(handle)));
        }
        finally
        {
            handle.Free();
        }
        return answer.Value ?? throw new OutputException(OutputStatus.Native, 0, "the query returned nothing");
    }

    /// <summary>Opens the device of <paramref name="config"/> exactly as <paramref name="request"/>
    /// asks, or throws. The audio thread starts at once and writes silence until the ring holds
    /// frames. An Android driver opens an <see cref="AndroidOutput"/>.</summary>
    /// <param name="config">The device</param>
    /// <param name="request">The rate, the representation and the ring</param>
    /// <returns>The open output</returns>
    public static Output Open(OutputConfig config, OutputRequest request)
    {
        Native.Request luxRequest;
        nint output;
        Native.Opened opened;
        Native.Config luxConfig;
        OutputHandle handle;
        OpenedOutput applied;

        RequireAbi();
        luxRequest = new Native.Request
        {
            RingFrames = request.RingFrames,
            Rate = request.Rate,
            Kind = (uint)request.Kind,
            Format = request.Format,
        };
        output = 0;
        opened = default;
        using (NativeConfig nativeConfig = new NativeConfig(config))
        {
            luxConfig = nativeConfig.Value;
            Native.Check(Native.LuxOpen(&luxConfig, &luxRequest, &output, &opened));
        }

        handle = new OutputHandle(output);
        try
        {
            applied = new OpenedOutput(
                opened.Id, opened.BufferFrames, opened.PeriodFrames, (SampleKind)opened.Kind, opened.Format,
                opened.FrameBytes, (Access)opened.Access, opened.Direct != 0, opened.PhysicalRate,
                opened.HardwareVolume != 0, opened.LatencyKnown != 0 ? opened.LatencySeconds : null,
                opened.LatencyFrames);
            if (config.Backend >= Backend.AndroidUsb)
                return new AndroidOutput(handle, applied);
            return new Output(handle, applied);
        }
        catch
        {
            handle.Dispose();
            throw;
        }
    }

    /// <summary>The level the ALSA <c>-V</c> control holds now, with no output open, which becomes
    /// the baseline of the changes followed as with <see cref="Output.ReadVolume"/>. The control
    /// stays open from the first open of its card with <see cref="VolumeMode.Hardware"/>.</summary>
    /// <returns>The level, or null while no control is open, when it does not read back, and on the
    /// other backends</returns>
    public static FollowedVolume? DeviceVolume()
    {
        Native.Volume volume;
        int status;

        RequireAbi();
        status = Native.LuxDeviceVolume(&volume);
        if (status == (int)OutputStatus.Volume)
            return null;

        Native.Check(status);
        return FollowedVolume.From(volume);
    }

    /// <summary>A new descriptor of the open file description of the Unix descriptor
    /// <paramref name="fd"/>, closed on exec. Throws <see cref="OutputStatus.Unsupported"/> on
    /// Windows.</summary>
    /// <param name="fd">An open descriptor</param>
    /// <returns>The duplicate, which the caller closes</returns>
    public static int Duplicate(int fd)
    {
        int duplicate;

        RequireAbi();
        Native.Check(Native.LuxFdDuplicate(fd, &duplicate));
        return duplicate;
    }

    /// <summary>Whether the Unix descriptor <paramref name="fd"/> is a pipe (FIFO) or a socket.
    /// Throws <see cref="OutputStatus.Unsupported"/> on Windows.</summary>
    /// <param name="fd">An open descriptor</param>
    /// <returns>True for a pipe or a socket</returns>
    public static bool IsPipeOrSocket(int fd)
    {
        uint pipeOrSocket;

        RequireAbi();
        Native.Check(Native.LuxFdIsPipeOrSocket(fd, &pipeOrSocket));
        return pipeOrSocket != 0;
    }

    /// <summary>Sets or clears <c>O_NONBLOCK</c> on the Unix descriptor <paramref name="fd"/>, keeping
    /// the other status flags. The flag belongs to the open file description: every descriptor of it
    /// sees the change. Throws <see cref="OutputStatus.Unsupported"/> on Windows.</summary>
    /// <param name="fd">An open descriptor</param>
    /// <param name="nonBlocking">True sets the flag, false clears it</param>
    /// <returns>Whether the flag was set before the call</returns>
    public static bool SetNonBlocking(int fd, bool nonBlocking)
    {
        uint previous;

        RequireAbi();
        Native.Check(Native.LuxFdSetNonblocking(fd, nonBlocking ? 1u : 0u, &previous));
        return previous != 0;
    }

    #endregion

    #region Internal methods

    /// <summary>Throws unless the library implements the interface this binding was written for;
    /// checked at the first use</summary>
    /// <exception cref="OutputException"><see cref="OutputStatus.Unsupported"/> for another
    /// interface</exception>
    internal static void RequireAbi()
    {
        uint version;

        if (s_checkedAbi)
            return;

        version = Native.LuxAbiVersion();
        if (version != Native.ABI_VERSION)
            throw new OutputException(
                OutputStatus.Unsupported, 0,
                $"the native library implements interface {version}, this binding interface {Native.ABI_VERSION}");
        s_checkedAbi = true;
    }

    #endregion

    #region Private methods

    /// <summary>Adds a device of <c>lux_devices</c> to the list of the context</summary>
    /// <param name="context">The <see cref="GCHandle"/> of the list</param>
    /// <param name="backend">The backend of the device</param>
    /// <param name="id">The full ID</param>
    /// <param name="name">The name the system shows</param>
    /// <param name="description">The description of the backend, or null</param>
    [UnmanagedCallersOnly(CallConvs = [typeof(CallConvCdecl)])]
    private static void OnDevice(void* context, uint backend, byte* id, byte* name, byte* description)
    {
        List<Device> devices = (List<Device>)GCHandle.FromIntPtr((nint)context).Target!;

        devices.Add(new Device(
            (Backend)backend, Marshal.PtrToStringUTF8((nint)id) ?? "", Marshal.PtrToStringUTF8((nint)name) ?? "",
            Marshal.PtrToStringUTF8((nint)description)));
    }

    /// <summary>Adds a control of <c>lux_mixers</c> to the list of the context</summary>
    /// <param name="context">The <see cref="GCHandle"/> of the list</param>
    /// <param name="name">The name of the control or endpoint</param>
    /// <param name="id">The endpoint ID, or null for an ALSA control</param>
    /// <param name="index">The index of the ALSA control</param>
    [UnmanagedCallersOnly(CallConvs = [typeof(CallConvCdecl)])]
    private static void OnMixer(void* context, byte* name, byte* id, uint index)
    {
        List<MixerControl> mixers = (List<MixerControl>)GCHandle.FromIntPtr((nint)context).Target!;

        mixers.Add(new MixerControl(Marshal.PtrToStringUTF8((nint)name) ?? "", Marshal.PtrToStringUTF8((nint)id), index));
    }

    /// <summary>Stores the answer of <c>lux_query</c> in the box of the context; a NaN dB bound is
    /// one the device does not declare</summary>
    /// <param name="context">The <see cref="GCHandle"/> of the box</param>
    /// <param name="id">The device the backend resolved, or null</param>
    /// <param name="name">The name the system shows, or null</param>
    /// <param name="supports">What the device takes</param>
    /// <param name="count">The number of <paramref name="supports"/></param>
    /// <param name="hardwareVolume">1 when the device has the control of <see cref="VolumeMode.Hardware"/></param>
    /// <param name="hardwareVolumeMinDb">The lowest level of an Android USB DAC, or NaN</param>
    /// <param name="hardwareVolumeMaxDb">The highest level of an Android USB DAC, or NaN</param>
    [UnmanagedCallersOnly(CallConvs = [typeof(CallConvCdecl)])]
    private static void OnQuery(
        void* context, byte* id, byte* name, Native.Support* supports, nuint count, uint hardwareVolume,
        double hardwareVolumeMinDb, double hardwareVolumeMaxDb)
    {
        StrongBox<DeviceQuery?> answer;
        Support[] described;
        Native.Support support;

        answer = (StrongBox<DeviceQuery?>)GCHandle.FromIntPtr((nint)context).Target!;
        described = new Support[(int)count];
        for (int i = 0; i < described.Length; i++)
        {
            support = supports[i];
            described[i] = new Support(
                (SupportKind)support.Kind, support.Format, (Access)support.Access,
                new ReadOnlySpan<uint>(support.Rates, (int)support.RateCount).ToArray(), support.RangeMinHz, support.RangeMaxHz);
        }
        answer.Value = new DeviceQuery(
            Marshal.PtrToStringUTF8((nint)id), Marshal.PtrToStringUTF8((nint)name), described, hardwareVolume != 0,
            double.IsNaN(hardwareVolumeMinDb) ? null : hardwareVolumeMinDb,
            double.IsNaN(hardwareVolumeMaxDb) ? null : hardwareVolumeMaxDb);
    }

    /// <summary>Hands an event of the library to the handler of <see cref="SetEventHandler"/></summary>
    /// <param name="context">The context of the callback, unused</param>
    /// <param name="nativeEvent">The event, valid during the call only</param>
    [UnmanagedCallersOnly(CallConvs = [typeof(CallConvCdecl)])]
    private static void OnEvent(void* context, Native.Event* nativeEvent)
    {
        OutputEvent outputEvent;

        switch (nativeEvent->Kind)
        {
            case Native.EVENT_LOST:
                outputEvent = new OutputLost(
                    nativeEvent->Output, (OutputStatus)nativeEvent->Status, Marshal.PtrToStringUTF8((nint)nativeEvent->Message) ?? "");
                break;
            case Native.EVENT_VOLUME:
                outputEvent = new VolumeChanged(FollowedVolume.From(*nativeEvent->Volume));
                break;
            case Native.EVENT_LOG:
                outputEvent = new LogLine(
                    (LogLevel)nativeEvent->Level, DateTimeOffset.UnixEpoch.AddTicks(nativeEvent->TimeNs / 100),
                    Marshal.PtrToStringUTF8((nint)nativeEvent->Function) ?? "", nativeEvent->Line,
                    Marshal.PtrToStringUTF8((nint)nativeEvent->Message) ?? "");
                break;
            default:
                return;
        }

        // An exception must not leave a callback of the library: the process would end
        try
        {
            s_events?.Invoke(outputEvent);
        }
        catch (Exception)
        {
        }
    }

    #endregion

    #region Properties

    /// <summary>The interface version the library implements</summary>
    public static uint AbiVersion => Native.LuxAbiVersion();

    /// <summary>The backends of this build</summary>
    public static IReadOnlyList<Backend> Backends
    {
        get
        {
            uint bits;

            RequireAbi();
            bits = Native.LuxBackends();
            return Enum.GetValues<Backend>().Where(backend => (bits & (1u << (int)backend)) != 0).ToArray();
        }
    }

    /// <summary>The standard PCM rates in Hz, descending</summary>
    public static IReadOnlyList<uint> StandardRates
    {
        get
        {
            uint* rates;
            nuint count;

            RequireAbi();
            rates = Native.LuxStandardRates(&count);
            return new ReadOnlySpan<uint>(rates, (int)count).ToArray();
        }
    }

    /// <summary>Nanoseconds on the monotonic clock of the positions</summary>
    public static ulong NowNs => Native.LuxNowNs();

    #endregion
}
