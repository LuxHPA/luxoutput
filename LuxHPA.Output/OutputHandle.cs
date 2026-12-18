// SPDX-FileCopyrightText: 2026 Simone Filippini <info@simonefilippini.it>
// SPDX-License-Identifier: GPL-3.0-or-later

using System.Runtime.InteropServices;

namespace LuxHPA.Output;

/// <summary>An open <c>lux_output</c>, closed when released</summary>
internal sealed class OutputHandle : SafeHandle
{
    #region Constructor

    /// <summary>The handle of an output <c>lux_open</c> opened</summary>
    /// <param name="output">The <c>lux_output</c></param>
    internal OutputHandle(nint output) : base(0, true)
    {
        this.SetHandle(output);
    }

    #endregion

    #region Protected methods

    /// <summary>Closes the output</summary>
    /// <returns>Always true: <c>lux_close</c> has no failure</returns>
    protected override bool ReleaseHandle()
    {
        Native.LuxClose(this.handle);
        return true;
    }

    #endregion

    #region Properties

    /// <summary>The handle holds no output</summary>
    public override bool IsInvalid => this.handle == 0;

    #endregion
}
