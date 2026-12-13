using System.Runtime.InteropServices;

namespace LuxHPA.Output;

/// <summary>A <c>lux_opus</c> decoder, destroyed when released</summary>
internal sealed class OpusHandle : SafeHandle
{
    #region Constructor

    /// <summary>The handle of a decoder <c>lux_opus_create</c> created</summary>
    /// <param name="decoder">The <c>lux_opus</c></param>
    internal OpusHandle(nint decoder) : base(0, true)
    {
        this.SetHandle(decoder);
    }

    #endregion

    #region Protected methods

    /// <summary>Destroys the decoder</summary>
    /// <returns>Always true: <c>lux_opus_destroy</c> has no failure</returns>
    protected override bool ReleaseHandle()
    {
        Native.LuxOpusDestroy(this.handle);
        return true;
    }

    #endregion

    #region Properties

    /// <summary>The handle holds no decoder</summary>
    public override bool IsInvalid => this.handle == 0;

    #endregion
}
