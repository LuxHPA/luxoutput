// SPDX-FileCopyrightText: 2026 Simone Filippini <info@simonefilippini.it>
// SPDX-License-Identifier: GPL-3.0-or-later

namespace LuxHPA.Output;

/// <summary>The single-producer side of the ring of an open output: frame n of the stream lives at
/// <c>(n % Capacity) * FrameBytes</c>; the application writes the frames the audio thread has made
/// room for and publishes them with a release store of the write index</summary>
public sealed unsafe class OutputRing
{
    #region Class fields

    /// <summary>The output whose ring this is, kept open while the ring is read or written</summary>
    private readonly OutputHandle _owner;

    /// <summary>The first byte of the ring</summary>
    private readonly byte* _data;

    /// <summary>Frames the application wrote in total</summary>
    private readonly ulong* _write;

    /// <summary>Frames the audio thread took in total</summary>
    private readonly ulong* _read;

    #endregion

    #region Constructor

    /// <summary>The ring of <paramref name="owner"/>, as <c>lux_ring</c> described it</summary>
    /// <param name="owner">The open output</param>
    /// <param name="info">The ring of the output</param>
    internal OutputRing(OutputHandle owner, Native.RingInfo info)
    {
        this._owner = owner;
        this._data = info.Data;
        this._write = info.Write;
        this._read = info.Read;
        this.Capacity = info.Capacity;
        this.FrameBytes = info.FrameBytes;
    }

    #endregion

    #region Public methods

    /// <summary>Opens a turn of writes: the output stays open until the writer is disposed</summary>
    /// <returns>The writer of the turn</returns>
    /// <exception cref="ObjectDisposedException">The output is closed</exception>
    public Writer Begin() => new Writer(this);

    /// <summary>Copies the whole frames of <paramref name="frames"/> that fit and publishes them</summary>
    /// <param name="frames">Frames in the representation of the ring</param>
    /// <returns>The frames written</returns>
    public ulong Write(ReadOnlySpan<byte> frames)
    {
        using (Writer writer = this.Begin())
            return writer.Write(frames);
    }

    #endregion

    #region Properties

    /// <summary>Frames the ring holds when full</summary>
    public ulong Capacity { get; }

    /// <summary>Bytes of one stereo frame</summary>
    public uint FrameBytes { get; }

    /// <summary>Frames the application can write now</summary>
    public ulong Free => this.Capacity - this.Queued;

    /// <summary>Frames the audio thread has not taken yet</summary>
    public ulong Queued
    {
        get
        {
            bool added;

            // The reference keeps the output open while its ring is read
            added = false;
            this._owner.DangerousAddRef(ref added);
            try
            {
                return Volatile.Read(ref *this._write) - Volatile.Read(ref *this._read);
            }
            finally
            {
                this._owner.DangerousRelease();
            }
        }
    }

    #endregion

    #region Nested classes

    /// <summary>One turn of writes on the ring: the reference it holds keeps the output open from
    /// <see cref="Begin"/> to <see cref="Dispose"/>, for any number of reads of <see cref="Free"/>
    /// and of writes</summary>
    public ref struct Writer : IDisposable
    {
        #region Class fields

        /// <summary>The ring the turn writes</summary>
        private readonly OutputRing _ring;

        /// <summary>The turn holds a reference on the output</summary>
        private bool _added;

        #endregion

        #region Constructor

        /// <summary>Opens a turn on <paramref name="ring"/></summary>
        /// <param name="ring">The ring to write</param>
        internal Writer(OutputRing ring)
        {
            this._ring = ring;
            this._added = false;
            ring._owner.DangerousAddRef(ref this._added);
        }

        #endregion

        #region Public methods

        /// <summary>Copies the whole frames of <paramref name="frames"/> that fit and publishes them</summary>
        /// <param name="frames">Frames in the representation of the ring</param>
        /// <returns>The frames written</returns>
        public readonly ulong Write(ReadOnlySpan<byte> frames)
        {
            OutputRing ring;
            ulong start;
            ulong count;
            ulong offset;
            ulong first;
            int total;
            int head;

            ring = this._ring;
            start = Volatile.Read(ref *ring._write);
            count = Math.Min((ulong)frames.Length / ring.FrameBytes, ring.Capacity - (start - Volatile.Read(ref *ring._read)));
            if (count == 0)
                return 0;

            // The frames that do not fit before the end of the ring continue from its start
            offset = start % ring.Capacity;
            first = Math.Min(count, ring.Capacity - offset);
            total = (int)(count * ring.FrameBytes);
            head = (int)(first * ring.FrameBytes);
            frames.Slice(0, head).CopyTo(new Span<byte>(ring._data + offset * ring.FrameBytes, head));
            frames.Slice(head, total - head).CopyTo(new Span<byte>(ring._data, total - head));
            Volatile.Write(ref *ring._write, start + count);
            return count;
        }

        /// <summary>Releases the reference of the turn</summary>
        public void Dispose()
        {
            if (!this._added)
                return;
            this._added = false;
            this._ring._owner.DangerousRelease();
        }

        #endregion

        #region Properties

        /// <summary>Frames the application can write now</summary>
        public readonly ulong Free => this._ring.Capacity - (Volatile.Read(ref *this._ring._write) - Volatile.Read(ref *this._ring._read));

        #endregion
    }

    #endregion
}
