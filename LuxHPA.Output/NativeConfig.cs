// SPDX-FileCopyrightText: 2026 Simone Filippini <info@simonefilippini.it>
// SPDX-License-Identifier: GPL-3.0-or-later

using System.Runtime.InteropServices;

namespace LuxHPA.Output;

/// <summary>An <see cref="OutputConfig"/> as the C interface takes it, with its strings in native
/// memory until disposed</summary>
internal readonly unsafe struct NativeConfig : IDisposable
{
    #region Class fields

    /// <summary>The UTF-8 device ID, 0 for the default device</summary>
    private readonly nint _device;

    /// <summary>The UTF-8 mixer name, 0 when there is none</summary>
    private readonly nint _mixer;

    #endregion

    #region Constructor

    /// <summary>The native form of <paramref name="config"/></summary>
    /// <param name="config">The configuration</param>
    internal NativeConfig(OutputConfig config)
    {
        this._device = config.Device is null ? 0 : Marshal.StringToCoTaskMemUTF8(config.Device);
        this._mixer = config.Mixer is null ? 0 : Marshal.StringToCoTaskMemUTF8(config.Mixer);
        this.Value = new Native.Config
        {
            Device = (byte*)this._device,
            Mixer = (byte*)this._mixer,
            AlsaBufferFrames = config.AlsaBufferFrames,
            AlsaPeriodFrames = config.AlsaPeriodFrames,
            Backend = (uint)config.Backend,
            Access = (uint)config.Access,
            Volume = (uint)config.Volume,
            PcmFormat = (uint?)config.PcmFormat ?? 0,
            DsdFormat = (uint?)config.DsdFormat ?? 0,
            Priority = config.Priority,
            AlsaBufferMs = config.AlsaBufferMs,
            AlsaPeriodCount = config.AlsaPeriodCount,
            AlsaIo = (uint)config.AlsaIo,
            AlsaFlags = (uint)config.AlsaFlags,
            MixerIndex = config.MixerIndex,
            OssBufferMs = config.OssBufferMs,
            LatencyMs = config.LatencyMs,
            AndroidTestFile = config.AndroidTestFile ? 1u : 0u,
        };
    }

    #endregion

    #region Public methods

    /// <summary>Frees the strings of the configuration</summary>
    public void Dispose()
    {
        Marshal.FreeCoTaskMem(this._device);
        Marshal.FreeCoTaskMem(this._mixer);
    }

    #endregion

    #region Properties

    /// <summary>The configuration, valid until this is disposed</summary>
    internal Native.Config Value { get; }

    #endregion
}
