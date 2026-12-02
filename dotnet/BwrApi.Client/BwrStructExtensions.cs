using BwrApi.Native;

namespace BwrApi.Client;

/// <summary>Managed reads of the fixed buffers of <see cref="BwrMenuControl"/> and <see cref="BwrLobby"/>, which are raw inline arrays in the native layout.</summary>
public static unsafe class BwrStructExtensions
{
    /// <summary>The name of the screen the row belongs to, such as <c>MainMenu</c>.</summary>
    public static string ScreenName(this in BwrMenuControl row)
    {
        fixed (byte* screen = row.Screen)
            return BwrSession.NulText(new ReadOnlySpan<byte>(screen, 64));
    }

    /// <summary>The text of the control as the game holds it (the screen's own name for a screen row).</summary>
    public static string ControlText(this in BwrMenuControl row)
    {
        fixed (byte* text = row.Text)
            return BwrSession.NulText(new ReadOnlySpan<byte>(text, 256));
    }

    /// <summary>The kind of lobby slot <paramref name="slot"/>: 0 to 7 the player slots, 8 to 11 the observer slots.</summary>
    /// <exception cref="ArgumentOutOfRangeException"><paramref name="slot"/> is not 0 to 11.</exception>
    public static BwrSlotKind SlotKind(this in BwrLobby lobby, int slot)
    {
        ArgumentOutOfRangeException.ThrowIfGreaterThan((uint)slot, 11u);
        fixed (byte* kinds = lobby.Kind)
            return (BwrSlotKind)kinds[slot];
    }

    /// <summary>The race of slot <paramref name="slot"/> as the lobby shows it; null for a slot that has none, as every observer slot.</summary>
    /// <exception cref="ArgumentOutOfRangeException"><paramref name="slot"/> is not 0 to 11.</exception>
    public static BwrRace? SlotRace(this in BwrLobby lobby, int slot)
    {
        ArgumentOutOfRangeException.ThrowIfGreaterThan((uint)slot, 11u);
        fixed (byte* races = lobby.Race)
            return slot >= 8 || races[slot] == byte.MaxValue ? null : (BwrRace)races[slot];
    }
}
