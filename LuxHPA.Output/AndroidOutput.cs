// SPDX-FileCopyrightText: 2026 Simone Filippini <info@simonefilippini.it>
// SPDX-License-Identifier: GPL-3.0-or-later

namespace LuxHPA.Output;

/// <summary>An output open on an Android driver: the common <see cref="Output"/>, plus the hardware
/// volume and mute of a USB DAC and what the driver granted</summary>
public sealed unsafe class AndroidOutput : Output
{
    #region Constructor

    /// <summary>The output of <paramref name="handle"/>, open on an Android driver</summary>
    /// <param name="handle">The open output</param>
    /// <param name="opened">What the open applied</param>
    internal AndroidOutput(OutputHandle handle, OpenedOutput opened) : base(handle, opened)
    {
    }

    #endregion

    #region Public methods

    /// <summary>Mutes or unmutes the DAC of an output of <see cref="Backend.AndroidUsb"/> that plays a
    /// test file (<see cref="OutputConfig.AndroidTestFile"/>)</summary>
    /// <param name="muted">Whether the DAC is muted</param>
    /// <exception cref="OutputException"><see cref="OutputStatus.Volume"/> on the other drivers;
    /// <see cref="OutputStatus.Invalid"/> when the output plays for the player, whose level
    /// <see cref="Output.SetVolume"/> sets; <see cref="OutputStatus.Native"/> when the DAC has no mute
    /// control or refuses it</exception>
    public void SetMute(bool muted)
    {
        Native.Check(Native.LuxAndroidSetMute(this.Handle, muted ? 1u : 0u));
    }

    /// <summary>Sets the hardware volume of the DAC of an output of <see cref="Backend.AndroidUsb"/> that
    /// plays a test file (<see cref="OutputConfig.AndroidTestFile"/>) to the highest step at or below
    /// <paramref name="db"/>, within its range. What the DAC reads back is the hardware volume of
    /// <see cref="Verify"/>.</summary>
    /// <param name="db">The level, in dB</param>
    /// <exception cref="OutputException"><see cref="OutputStatus.Volume"/> on the other drivers;
    /// <see cref="OutputStatus.Invalid"/> when <paramref name="db"/> is not finite or the output plays for
    /// the player, which sets its volume with <see cref="Output.SetVolume"/>;
    /// <see cref="OutputStatus.Native"/> when the DAC has no volume control or refuses the
    /// level</exception>
    public void SetVolumeDb(double db)
    {
        Native.Check(Native.LuxAndroidSetVolumeDb(this.Handle, db));
    }

    /// <summary>What the open driver granted, as JSON: certainty, gaps, reasons, facts and the
    /// hardware volume of a USB DAC</summary>
    /// <returns>The JSON text</returns>
    /// <exception cref="OutputException"><see cref="OutputStatus.Invalid"/> before the driver
    /// opens</exception>
    public string Verify()
    {
        return AndroidNative.Reply(context => Native.LuxAndroidVerify(this.Handle, &AndroidNative.OnText, (void*)context));
    }

    #endregion
}
