// SPDX-FileCopyrightText: 2026 Simone Filippini <info@simonefilippini.it>
// SPDX-License-Identifier: GPL-3.0-or-later

using System.Runtime.CompilerServices;
using System.Runtime.InteropServices;

namespace LuxHPA.Output;

/// <summary>The Android APIs the library needs, implemented by the application, as
/// <c>lux_android_callbacks</c> of <c>include/luxoutput.h</c>. Every member is set:
/// <see cref="AndroidNative.Init"/> refuses a table with a null member, naming it. Each callback with a
/// reply returns 0 with its result in the reply, or nonzero after calling the reply with why it failed;
/// none runs on an audio thread. A reply is a <c>lux_text_fn</c>: it takes its context and a
/// NUL-terminated UTF-8 string, valid during the call only.</summary>
[StructLayout(LayoutKind.Sequential)]
public unsafe struct AndroidCallbacks
{
    /// <summary>The context every callback receives first</summary>
    public void* Context;

    /// <summary>The <c>JavaVM*</c> of the process</summary>
    public void* JavaVm;

    /// <summary>Replies with the build, the audio properties and the direct profiles of the
    /// device, as JSON</summary>
    public delegate* unmanaged[Cdecl]<void*, delegate* unmanaged[Cdecl]<void*, byte*, void>, void*, int>
        DescribeSystem;

    /// <summary>Replies with the output devices of <c>AudioManager</c> and the attached USB audio
    /// devices, as JSON</summary>
    public delegate* unmanaged[Cdecl]<void*, delegate* unmanaged[Cdecl]<void*, byte*, void>, void*, int>
        DescribeDevices;

    /// <summary>Returns <c>AudioTrack.getMinBufferSize</c> for a rate, a channel mask and an
    /// encoding, or the error code it returned</summary>
    public delegate* unmanaged[Cdecl]<void*, uint, int, int, int> MinBufferSize;

    /// <summary>Builds a media <c>AudioTrack</c> routed to a device, from the device id, the rate,
    /// the encoding, the channel mask, the buffer size in bytes and whether it uses HW A/V sync.
    /// On 0 it stores a JNI global reference to the track, which the library releases and
    /// deletes.</summary>
    public delegate* unmanaged[Cdecl]<void*, int, uint, int, int, int, uint, void**,
        delegate* unmanaged[Cdecl]<void*, byte*, void>, void*, int> OpenTrack;

    /// <summary>Replies, as JSON, whether a track of <see cref="OpenTrack"/> goes straight to the
    /// HAL</summary>
    public delegate* unmanaged[Cdecl]<void*, void*, delegate* unmanaged[Cdecl]<void*, byte*, void>, void*,
        int> ProbeDirect;

    /// <summary>Sets the bit-perfect mixer attributes of a device for media, from the device id,
    /// the rate, the encoding and the channel mask, and stores 1 when Android took them</summary>
    public delegate* unmanaged[Cdecl]<void*, int, uint, int, int, uint*,
        delegate* unmanaged[Cdecl]<void*, byte*, void>, void*, int> SetBitPerfectMixer;

    /// <summary>Replies with the preferred mixer attributes of a device for media as JSON, or
    /// <c>null</c> when none</summary>
    public delegate* unmanaged[Cdecl]<void*, int, delegate* unmanaged[Cdecl]<void*, byte*, void>, void*,
        int> PreferredMixer;

    /// <summary>Clears the preferred mixer attributes of a device for media</summary>
    public delegate* unmanaged[Cdecl]<void*, int, void> ClearMixer;

    /// <summary>Routes the routing proxy of an OpenSL ES player, a JNI global reference it keeps,
    /// to a device, and stores 1 when it took the device</summary>
    public delegate* unmanaged[Cdecl]<void*, void*, int, uint*, delegate* unmanaged[Cdecl]<void*, byte*, void>,
        void*, int> RouteProxy;

    /// <summary>Replies with the audio ports and patches of the audio policy as JSON, or
    /// <c>null</c> from Android 9</summary>
    public delegate* unmanaged[Cdecl]<void*, delegate* unmanaged[Cdecl]<void*, byte*, void>, void*, int>
        AudioRoutes;

    /// <summary>Replies with the output of <c>getprop</c>, for the dump</summary>
    public delegate* unmanaged[Cdecl]<void*, delegate* unmanaged[Cdecl]<void*, byte*, void>, void*, int>
        SystemProperties;

    /// <summary>Replies with the members of the framework audio classes as JSON, or <c>null</c>
    /// from Android 9, for the dump</summary>
    public delegate* unmanaged[Cdecl]<void*, delegate* unmanaged[Cdecl]<void*, byte*, void>, void*, int>
        FrameworkMembers;

    /// <summary>Replies with the readable rows of <c>Settings.System</c> and
    /// <c>Settings.Global</c> as JSON, for the dump</summary>
    public delegate* unmanaged[Cdecl]<void*, delegate* unmanaged[Cdecl]<void*, byte*, void>, void*, int>
        Settings;

    /// <summary>Asks the user for the permission to use the USB device of a name</summary>
    public delegate* unmanaged[Cdecl]<void*, byte*, delegate* unmanaged[Cdecl]<void*, byte*, void>, void*,
        int> RequestUsbPermission;

    /// <summary>Opens the USB device of a name and stores the usbfs descriptor of the
    /// connection, open until <see cref="CloseUsbDevice"/></summary>
    public delegate* unmanaged[Cdecl]<void*, byte*, int*, delegate* unmanaged[Cdecl]<void*, byte*, void>,
        void*, int> OpenUsbDevice;

    /// <summary>Closes the connection of a descriptor of <see cref="OpenUsbDevice"/></summary>
    public delegate* unmanaged[Cdecl]<void*, int, void> CloseUsbDevice;

    /// <summary>Tells the application that the outputs or their specifications changed outside
    /// one of its calls</summary>
    public delegate* unmanaged[Cdecl]<void*, void> OutputsChanged;
}

/// <summary>The <c>lux_android_*</c> functions of <c>include/luxoutput.h</c>. Each throws an
/// <see cref="OutputException"/> with the reason the library gives when the call fails.</summary>
public static unsafe class AndroidNative
{
    #region Public methods

    /// <summary>Starts the Android drivers on <paramref name="callbacks"/>, which stay valid for the
    /// life of the process. A later call reads the outputs again and keeps the callbacks of the
    /// first.</summary>
    /// <param name="callbacks">The callback table</param>
    /// <exception cref="OutputException">The library failed the call, for the reason it gives</exception>
    public static void Init(AndroidCallbacks* callbacks)
    {
        NativeOutput.RequireAbi();
        Native.Check(Native.LuxAndroidInit(callbacks));
    }

    /// <summary>The outputs and the drivers that play on each, as JSON</summary>
    /// <returns>The JSON text</returns>
    /// <exception cref="OutputException">The library failed the call, for the reason it gives</exception>
    public static string Outputs()
    {
        return Reply(context => Native.LuxAndroidOutputs(&OnText, (void*)context));
    }

    /// <summary>The specifications of an output, as JSON sections</summary>
    /// <param name="outputId">The id of the output</param>
    /// <returns>The JSON text</returns>
    /// <exception cref="OutputException">The library failed the call, for the reason it gives</exception>
    public static string Specs(string outputId)
    {
        return Reply(context => Native.LuxAndroidSpecs(outputId, &OnText, (void*)context));
    }

    /// <summary>Applies a JSON object whose keys are each optional: <c>usb</c>,
    /// <c>builtInDac</c> and <c>chosen</c> (<c>output</c> and <c>backend</c>; an empty
    /// <c>output</c> clears the choice)</summary>
    /// <param name="json">The configuration</param>
    /// <exception cref="OutputException">The library failed the call, for the reason it gives</exception>
    public static void Configure(string json)
    {
        NativeOutput.RequireAbi();
        Native.Check(Native.LuxAndroidConfigure(json));
    }

    /// <summary>Asks the user for the permission a USB output needs</summary>
    /// <param name="outputId">The id of the output</param>
    /// <exception cref="OutputException">The library failed the call, for the reason it gives</exception>
    public static void RequestPermission(string outputId)
    {
        NativeOutput.RequireAbi();
        Native.Check(Native.LuxAndroidRequestPermission(outputId));
    }

    /// <summary>The whole state of the drivers as text, a line each: the device, every output with its
    /// specifications and the drivers that reach it, and the audio policy</summary>
    /// <returns>The text</returns>
    /// <exception cref="OutputException">The library failed the call, for the reason it gives</exception>
    public static string Dump()
    {
        return Reply(context => Native.LuxAndroidDump(&OnText, (void*)context));
    }

    /// <summary>The git commit and the build of the library</summary>
    /// <returns>The text</returns>
    /// <exception cref="OutputException">The library failed the call, for the reason it gives</exception>
    public static string Version()
    {
        return Reply(context => Native.LuxAndroidVersion(&OnText, (void*)context));
    }

    #endregion

    #region Internal methods

    /// <summary>The text that <paramref name="call"/> hands <see cref="OnText"/> with the context it
    /// receives</summary>
    /// <param name="call">The call, given the context as a pointer</param>
    /// <returns>The text, empty when the call replied with none</returns>
    /// <exception cref="OutputException">The library failed the call, for the reason it gives</exception>
    internal static string Reply(Func<nint, int> call)
    {
        StrongBox<string?> text;
        GCHandle handle;

        NativeOutput.RequireAbi();
        text = new StrongBox<string?>();
        handle = GCHandle.Alloc(text);
        try
        {
            Native.Check(call(GCHandle.ToIntPtr(handle)));
        }
        finally
        {
            handle.Free();
        }
        return text.Value ?? "";
    }

    /// <summary>Stores a text result in the <see cref="StrongBox{T}"/> of its context</summary>
    /// <param name="context">The handle of the box</param>
    /// <param name="text">The NUL-terminated UTF-8 text</param>
    [UnmanagedCallersOnly(CallConvs = [typeof(CallConvCdecl)])]
    internal static void OnText(void* context, byte* text)
    {
        StrongBox<string?> box = (StrongBox<string?>)GCHandle.FromIntPtr((nint)context).Target!;

        box.Value = Marshal.PtrToStringUTF8((nint)text);
    }

    #endregion
}
