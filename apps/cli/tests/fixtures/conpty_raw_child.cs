// Test-only console fixture for apps/cli/tests/windows_conpty_helper.rs.
// It exercises a real ConPTY child: raw console input (no echo/line mode),
// delayed reads, exact byte accounting, continuous output and size queries.
using System;
using System.Diagnostics;
using System.Globalization;
using System.IO;
using System.Runtime.InteropServices;
using System.Text;
using System.Threading;

static class ConptyRawChild {
    private const int STD_INPUT_HANDLE = -10;
    private const uint ENABLE_PROCESSED_INPUT = 0x0001;
    private const uint ENABLE_LINE_INPUT = 0x0002;
    private const uint ENABLE_ECHO_INPUT = 0x0004;
    private const uint ENABLE_QUICK_EDIT_MODE = 0x0040;

    [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)]
    private struct KEY_EVENT_RECORD {
        [MarshalAs(UnmanagedType.Bool)] public bool KeyDown;
        public ushort RepeatCount;
        public ushort VirtualKeyCode;
        public ushort VirtualScanCode;
        [MarshalAs(UnmanagedType.U2)] public char UnicodeChar;
        public uint ControlKeyState;
    }

    [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)]
    private struct INPUT_RECORD {
        public ushort EventType;
        public KEY_EVENT_RECORD KeyEvent;
    }

    [StructLayout(LayoutKind.Sequential)]
    private struct COORD {
        public short X;
        public short Y;
    }

    [StructLayout(LayoutKind.Sequential)]
    private struct SMALL_RECT {
        public short Left;
        public short Top;
        public short Right;
        public short Bottom;
    }

    [StructLayout(LayoutKind.Sequential)]
    private struct CONSOLE_SCREEN_BUFFER_INFO {
        public COORD Size;
        public COORD CursorPosition;
        public ushort Attributes;
        public SMALL_RECT Window;
        public COORD MaximumWindowSize;
    }

    [DllImport("kernel32.dll", SetLastError = true)]
    private static extern IntPtr GetStdHandle(int nStdHandle);
    [DllImport("kernel32.dll", SetLastError = true)]
    private static extern bool GetConsoleMode(IntPtr hConsoleHandle, out uint lpMode);
    [DllImport("kernel32.dll", SetLastError = true)]
    private static extern bool SetConsoleMode(IntPtr hConsoleHandle, uint dwMode);
    [DllImport("kernel32.dll", SetLastError = true, CharSet = CharSet.Unicode)]
    private static extern bool ReadConsoleInputW(IntPtr hConsoleInput, [Out] INPUT_RECORD[] lpBuffer,
        uint nLength, out uint lpNumberOfEventsRead);
    [DllImport("kernel32.dll", SetLastError = true)]
    private static extern uint WaitForSingleObject(IntPtr hHandle, uint dwMilliseconds);
    [DllImport("kernel32.dll", SetLastError = true)]
    private static extern bool GetConsoleScreenBufferInfo(IntPtr hConsoleOutput,
        out CONSOLE_SCREEN_BUFFER_INFO lpConsoleScreenBufferInfo);

    private static int RunRaw(int delayMs, int expectedBytes, string outFile) {
        IntPtr input = GetStdHandle(STD_INPUT_HANDLE);
        uint mode;
        if (!GetConsoleMode(input, out mode)) { return 10; }
        uint raw = mode & ~(ENABLE_PROCESSED_INPUT | ENABLE_LINE_INPUT | ENABLE_ECHO_INPUT | ENABLE_QUICK_EDIT_MODE);
        if (!SetConsoleMode(input, raw)) { return 11; }
        Console.Out.WriteLine("RAW_READY");
        Console.Out.Flush();
        if (delayMs > 0) { Thread.Sleep(delayMs); }
        MemoryStream captured = new MemoryStream();
        Stopwatch elapsed = Stopwatch.StartNew();
        INPUT_RECORD[] batch = new INPUT_RECORD[64];
        while (captured.Length < expectedBytes) {
            if (elapsed.ElapsedMilliseconds > 15000) {
                File.WriteAllBytes(outFile, captured.ToArray());
                Console.Out.WriteLine("RAW_TIMEOUT " + captured.Length.ToString(CultureInfo.InvariantCulture));
                Console.Out.Flush();
                return 3;
            }
            uint wait = WaitForSingleObject(input, 50);
            if (wait != 0) { continue; }
            uint read;
            if (!ReadConsoleInputW(input, batch, (uint)batch.Length, out read)) { return 12; }
            for (uint i = 0; i < read && captured.Length < expectedBytes; i++) {
                if (batch[i].EventType != 1 || !batch[i].KeyEvent.KeyDown) { continue; }
                char ch = batch[i].KeyEvent.UnicodeChar;
                if (ch == '\0') { continue; }
                byte[] encoded = Encoding.UTF8.GetBytes(new char[] { ch });
                int repetitions = Math.Min((int)batch[i].KeyEvent.RepeatCount, expectedBytes - (int)captured.Length);
                for (int r = 0; r < repetitions; r++) {
                    // A multi-byte character must not be split across the cap;
                    // tests send whole characters and an exact byte count.
                    if (captured.Length + encoded.Length > expectedBytes) { break; }
                    captured.Write(encoded, 0, encoded.Length);
                }
            }
        }
        byte[] bytes = captured.ToArray();
        File.WriteAllBytes(outFile, bytes);
        Console.Out.WriteLine("RAW_DONE " + bytes.Length.ToString(CultureInfo.InvariantCulture));
        Console.Out.Flush();
        return 0;
    }

    private static int RunFlood(int lines, string tailPrefix, string tailSuffix) {
        Stream stdout = Console.OpenStandardOutput();
        byte[] buffer = Encoding.ASCII.GetBytes("FLOOD-LINE-000000 0123456789abcdefghijklmnopqrstuvwxyzABCDEF\r\n");
        for (int i = 0; i < lines; i++) {
            string number = i.ToString("D6", CultureInfo.InvariantCulture);
            byte[] digits = Encoding.ASCII.GetBytes(number);
            Array.Copy(digits, 0, buffer, 11, 6);
            stdout.Write(buffer, 0, buffer.Length);
            if ((i % 64) == 63) { stdout.Flush(); }
        }
        byte[] tailBytes = Encoding.ASCII.GetBytes(tailPrefix + tailSuffix + "\r\n");
        stdout.Write(tailBytes, 0, tailBytes.Length);
        stdout.Flush();
        return 0;
    }

    private static int RunSize() {
        IntPtr output = GetStdHandle(-11);
        CONSOLE_SCREEN_BUFFER_INFO info;
        if (!GetConsoleScreenBufferInfo(output, out info)) { return 20; }
        int cols = info.Window.Right - info.Window.Left + 1;
        int rows = info.Window.Bottom - info.Window.Top + 1;
        Console.Out.WriteLine("SIZE " + cols.ToString(CultureInfo.InvariantCulture) + " " + rows.ToString(CultureInfo.InvariantCulture));
        Console.Out.Flush();
        return 0;
    }

    [STAThread]
    private static int Main(string[] args) {
        if (args.Length == 0) { return 2; }
        switch (args[0]) {
            case "raw":
                if (args.Length != 4) { return 2; }
                return RunRaw(int.Parse(args[1], CultureInfo.InvariantCulture),
                    int.Parse(args[2], CultureInfo.InvariantCulture), args[3]);
            case "flood":
                if (args.Length != 4) { return 2; }
                return RunFlood(int.Parse(args[1], CultureInfo.InvariantCulture), args[2], args[3]);
            case "size":
                return RunSize();
            case "exit":
                if (args.Length == 2) {
                    Console.Out.WriteLine("EXIT_MARKER " + args[1]);
                    Console.Out.Flush();
                    return int.Parse(args[1], CultureInfo.InvariantCulture);
                }
                return 2;
            default:
                return 2;
        }
    }
}
