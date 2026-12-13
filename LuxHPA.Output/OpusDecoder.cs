namespace LuxHPA.Output;

/// <summary>The libopus decoder of the library, built on Android only: stereo at 48 kHz in float. One thread at a time
/// uses it.</summary>
public sealed unsafe class OpusDecoder : IOpusDecoder
{
    #region Constants

    /// <summary>The channels of the decoded frames</summary>
    public const int CHANNELS = 2;

    /// <summary>The frames of the longest Opus packet, 120 ms at 48 kHz</summary>
    public const int MAX_PACKET_FRAMES = 5760;

    #endregion

    #region Fields

    /// <summary>The <c>lux_opus</c> of the decoder</summary>
    private readonly OpusHandle _handle;

    #endregion

    #region Constructor

    /// <summary>A decoder at the start of a stream</summary>
    /// <exception cref="OutputException">The library failed the call, for the reason it gives</exception>
    public OpusDecoder()
    {
        nint decoder;

        NativeOutput.RequireAbi();
        Native.Check(Native.LuxOpusCreate(&decoder));
        this._handle = new OpusHandle(decoder);
    }

    #endregion

    #region Public methods

    /// <summary>Decodes one packet into <paramref name="pcm"/>, interleaved</summary>
    /// <param name="packet">The packet</param>
    /// <param name="pcm">Receives the frames: <see cref="MAX_PACKET_FRAMES"/> frames hold any packet</param>
    /// <returns>The frames decoded</returns>
    /// <exception cref="OutputException">The library failed the call, for the reason it gives</exception>
    public int Decode(ReadOnlySpan<byte> packet, Span<float> pcm)
    {
        uint frames;

        fixed (byte* data = packet)
        fixed (float* samples = pcm)
            Native.Check(Native.LuxOpusDecode(this._handle, data, (nuint)packet.Length, samples, (uint)(pcm.Length / CHANNELS), &frames));
        return (int)frames;
    }

    /// <summary>Returns the decoder to the start of a stream</summary>
    /// <exception cref="OutputException">The library failed the call, for the reason it gives</exception>
    public void Reset()
    {
        Native.Check(Native.LuxOpusReset(this._handle));
    }

    /// <summary>Destroys the decoder</summary>
    public void Dispose()
    {
        this._handle.Dispose();
    }

    #endregion
}
