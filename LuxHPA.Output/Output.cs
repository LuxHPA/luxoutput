// SPDX-FileCopyrightText: 2026 Simone Filippini <info@simonefilippini.it>
// SPDX-License-Identifier: GPL-3.0-or-later

namespace LuxHPA.Output;

/// <summary>An open output: its ring, its position and the requests its owner thread serves.
/// One call at a time; <see cref="Dispose"/> stops the audio thread and closes the device.</summary>
public unsafe class Output : IDisposable
{
    #region Constructor

    /// <summary>The output of <paramref name="handle"/>, with its ring</summary>
    /// <param name="handle">The open output</param>
    /// <param name="opened">What the open applied</param>
    internal Output(OutputHandle handle, OpenedOutput opened)
    {
        Native.RingInfo info;

        this.Handle = handle;
        this.Opened = opened;
        Native.Check(Native.LuxRing(handle, &info));
        this.Ring = new OutputRing(handle, info);
    }

    #endregion

    #region Public methods

    /// <summary>Throws the failure that lost the output, once <see cref="OutputState.Lost"/> says it
    /// is lost; <see cref="Flush"/>, <see cref="Drained"/> and the volume calls throw it too</summary>
    public void ThrowIfLost()
    {
        Native.Check(Native.LuxLost(this.Handle));
    }

    /// <summary>Drops the frames the device has not taken yet: the ring, and the device buffer where
    /// the backend drops it. The position and the silence of <see cref="State"/> start again, the
    /// underruns go on counting. The ring is not written during the call.</summary>
    public void Flush()
    {
        Native.Check(Native.LuxFlush(this.Handle));
    }

    /// <summary>Asks the device once whether what the ring holds has left it as a format change needs.
    /// The owner thread answers within one of its turns: an ASIO turn lasts up to 10 ms, and the OSS
    /// call that finds at most two turns of audio queued waits in <c>SNDCTL_DSP_SYNC</c> for the rest.
    /// ALSA, OSS and WASAPI have drained once the device has played or read it; CoreAudio and ASIO
    /// once the frames have played by the time the device gives, throwing
    /// <see cref="OutputStatus.Completion"/> when that time is unknown.
    /// The first call starts the drain, which lasts until the output drains, <see cref="Flush"/> or
    /// <see cref="Dispose"/>: OSS writes only the ring meanwhile. The caller bounds the drain; a
    /// failure loses the output.</summary>
    /// <returns>Whether the output has drained</returns>
    public bool Drained()
    {
        uint drained;

        Native.Check(Native.LuxDrained(this.Handle, &drained));
        return drained != 0;
    }

    /// <summary>Whether the player plays: an empty ring counts as an underrun only while it does</summary>
    /// <param name="playing">The player plays</param>
    public void SetPlaying(bool playing)
    {
        Native.Check(Native.LuxSetPlaying(this.Handle, playing ? 1u : 0u));
    }

    /// <summary>Sets the hardware volume, gains in 16.16 (0 sets the minimum of the control, the
    /// samples stay untouched), and returns the level the control holds</summary>
    /// <param name="leftGain">Left gain in 16.16</param>
    /// <param name="rightGain">Right gain in 16.16</param>
    /// <returns>The level the control holds, with <see cref="HardwareLevel.Refused"/> when the device
    /// rejected the write</returns>
    public HardwareLevel SetVolume(int leftGain, int rightGain)
    {
        Native.Level level;

        Native.Check(Native.LuxSetVolume(this.Handle, leftGain, rightGain, &level));
        return HardwareLevel.From(level);
    }

    /// <summary>The level the control holds now, which becomes the baseline of the changes followed</summary>
    /// <returns>The level and what the player adopts for it</returns>
    public FollowedVolume ReadVolume()
    {
        Native.Volume volume;

        Native.Check(Native.LuxReadVolume(this.Handle, &volume));
        return FollowedVolume.From(volume);
    }

    /// <summary>Stops the audio thread and closes the device</summary>
    public void Dispose()
    {
        this.Handle.Dispose();
    }

    #endregion

    #region Properties

    /// <summary>The <c>lux_output</c> of the output</summary>
    private protected OutputHandle Handle { get; }

    /// <summary>What the open applied</summary>
    public OpenedOutput Opened { get; }

    /// <summary>The ring the application fills</summary>
    public OutputRing Ring { get; }

    /// <summary>The latest position and the counters</summary>
    public OutputState State
    {
        get
        {
            Native.State state;

            Native.Check(Native.LuxStatus(this.Handle, &state));
            return new OutputState(
                state.Known != 0 ? state.Presented : null, state.Delay, state.TimeNs, state.Silence, state.SilencePresented,
                state.Underruns, (OutputStatus)state.Lost, state.Measured != 0, state.LatencyKnown != 0 ? state.LatencySeconds : null,
                state.LatencyFrames);
        }
    }

    #endregion
}
