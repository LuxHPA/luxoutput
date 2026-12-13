namespace LuxHPA.Output;

/// <summary>A stereo Opus decoder at 48 kHz in float, used from one thread at a time</summary>
public interface IOpusDecoder : IDisposable
{
    /// <summary>Decodes one packet into <paramref name="pcm"/>, interleaved</summary>
    /// <param name="packet">The packet</param>
    /// <param name="pcm">Receives the frames: <see cref="OpusDecoder.MAX_PACKET_FRAMES"/> frames hold any packet</param>
    /// <returns>The frames decoded</returns>
    /// <exception cref="OutputException">The decoder refused the packet, for the reason it gives</exception>
    int Decode(ReadOnlySpan<byte> packet, Span<float> pcm);

    /// <summary>Returns the decoder to the start of a stream</summary>
    /// <exception cref="OutputException">The decoder failed the reset, for the reason it gives</exception>
    void Reset();
}
