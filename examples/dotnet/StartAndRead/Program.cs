using BwrApi.Client;
using BwrApi.Native;

string executable = args.Length > 0 ? args[0] : @"C:\Program Files (x86)\Battle.net\StarCraft\x86_64\StarCraft.exe";
try
{
    uint processId = BwrSession.StartGame(new BwrGameStartOptions(executable));
    using BwrSession session = BwrSession.OpenWithCommands(processId, TimeSpan.FromSeconds(60));
    session.Subscribe(BwrSource.Units | BwrSource.Players);
    Console.WriteLine("Start a match in the game (a single player game is enough); your units are printed here.");
    while (true)
    {
        if (!session.Step(TimeSpan.FromSeconds(1)) || !session.TryAcquire(out BwrFrameLease? lease))
        {
            Thread.Sleep(100); // no match is running yet, or no new frame
            continue;
        }
        using (lease)
        {
            ref readonly BwrFrame frame = ref lease.Frame;
            BwrUnits units = frame.Units!.Value;
            for (int row = 0; row < (int)units.Rows; row++)
            {
                if (units.Owner[row] == frame.LocalPlayer)
                    Console.WriteLine($"{frame.GameFrame}: unit {units.Id[row]} type {units.UnitType[row]} at {units.X[row]},{units.Y[row]}");
            }
        }
    }
}
catch (Exception error) when (error is BwrException or BwrLibraryException or TimeoutException)
{
    Console.Error.WriteLine($"stopped: {error.Message}"); // the game cannot be started, or it ended
    return 1;
}
