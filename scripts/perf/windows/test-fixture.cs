// Synthetic process/window fixture for scripts/perf/windows/test-runner.ps1.
// It is test-only: no production code depends on it and it never reads the
// owner's real AgentLink profile. Behavior is selected by ALP_FIXTURE_MODE.
using System;
using System.Collections;
using System.Collections.Generic;
using System.Diagnostics;
using System.Globalization;
using System.IO;
using System.Reflection;
using System.Runtime.InteropServices;
using System.Text;
using System.Threading;
using System.Windows.Forms;

static class Native {
    [DllImport("user32.dll")]
    public static extern bool IsWindowVisible(IntPtr hWnd);
    [DllImport("user32.dll")]
    public static extern bool IsIconic(IntPtr hWnd);
    [DllImport("user32.dll")]
    public static extern bool ShowWindow(IntPtr hWnd, int nCmdShow);
}

sealed class FixtureForm : Form {
    private readonly string mode;
    private readonly long startupMs;
    private readonly string metricsPath;
    private readonly System.Windows.Forms.Timer metricTimer;
    private readonly System.Windows.Forms.Timer behaviorTimer;
    private long hiddenSinceTicks;
    private bool reappeared;
    private long counter;

    [DllImport("user32.dll")]
    private static extern bool ShowWindow(IntPtr hWnd, int nCmdShow);

    public FixtureForm(string mode, long startupMs) {
        this.mode = mode;
        this.startupMs = startupMs;
        this.metricsPath = Environment.GetEnvironmentVariable("AGENTLINK_PERF_METRICS_FILE");
        this.Text = "AgentLinkPerfFixture";
        this.Width = 320;
        this.Height = 200;
        this.ShowInTaskbar = true;
        this.StartPosition = FormStartPosition.Manual;
        this.Location = new System.Drawing.Point(80, 80);
        if (mode == "minimized") {
            this.WindowState = FormWindowState.Minimized;
        }
        this.metricTimer = new System.Windows.Forms.Timer();
        this.metricTimer.Interval = 1000;
        this.metricTimer.Tick += delegate { this.WriteMetric(); };
        this.behaviorTimer = new System.Windows.Forms.Timer();
        if (mode == "reshow") {
            // Simulate a window that immediately defeats every hide request.
            this.behaviorTimer.Interval = 50;
            this.behaviorTimer.Tick += delegate {
                if (this.IsHandleCreated && !Native.IsWindowVisible(this.Handle)) {
                    ShowWindow(this.Handle, 1);
                }
            };
        } else if (mode == "reappear") {
            // Hide succeeds first, then the window reappears mid-measurement.
            this.behaviorTimer.Interval = 100;
            this.behaviorTimer.Tick += delegate {
                if (!this.IsHandleCreated) { return; }
                if (Native.IsWindowVisible(this.Handle)) {
                    Interlocked.Exchange(ref this.hiddenSinceTicks, 0);
                    return;
                }
                long now = DateTime.UtcNow.Ticks;
                long prior = Interlocked.Read(ref this.hiddenSinceTicks);
                if (prior == 0) {
                    Interlocked.Exchange(ref this.hiddenSinceTicks, now);
                } else if (!this.reappeared && (now - prior) >= TimeSpan.TicksPerMillisecond * 8000) {
                    this.reappeared = true;
                    ShowWindow(this.Handle, 1);
                }
            };
        }
        this.Load += delegate {
            this.WriteMetric();
            this.metricTimer.Start();
            if (mode == "reshow" || mode == "reappear") {
                this.behaviorTimer.Start();
            }
        };
        this.FormClosed += delegate {
            this.metricTimer.Stop();
            this.behaviorTimer.Stop();
        };
    }

    private bool WindowVisible() {
        return this.IsHandleCreated && Native.IsWindowVisible(this.Handle) && !Native.IsIconic(this.Handle);
    }

    private void WriteMetric() {
        if (String.IsNullOrEmpty(this.metricsPath)) { return; }
        try {
            long now = DateTimeOffset.UtcNow.ToUnixTimeMilliseconds();
            long n = Interlocked.Increment(ref this.counter) - 1;
            bool visible = this.WindowVisible();
            string line = String.Format(
                CultureInfo.InvariantCulture,
                "{{\"ts_unix_ms\":{0},\"desktop\":{{\"state_materialization_passes\":0,\"state_materialized_sections\":0,\"state_ipc_requests\":0,\"shared_tauri_ipc_requests\":0,\"shared_discovery_probes\":0,\"shared_probe_reasons\":{{}},\"shared_endpoint_present\":false,\"shared_watching\":false,\"shared_probe_interval_sum_ms\":0,\"shared_probe_interval_count\":0,\"shared_watch_calls\":0,\"shared_events_emitted\":0,\"webview_ready\":true,\"webview_ready_unix_ms\":{1},\"window_visible\":{2}}},\"transfer_memory\":{{}}}}\n",
                now, this.startupMs, visible ? "true" : "false");
            File.AppendAllText(this.metricsPath, line, new UTF8Encoding(false));
        } catch {
            // The fixture must keep pumping messages even if its temporary
            // metrics file is being removed during cleanup.
        }
    }
}

static class FixtureProgram {
    private static bool HasArg(string[] args, string name) {
        foreach (string arg in args) {
            if (arg == name) { return true; }
        }
        return false;
    }

    private static void SpawnWebViewChild(string profile) {
        string tmp = Environment.GetEnvironmentVariable("USERPROFILE");
        if (String.IsNullOrEmpty(tmp)) { throw new InvalidOperationException("USERPROFILE missing"); }
        string bin = Path.Combine(tmp, "webview-bin");
        Directory.CreateDirectory(bin);
        string dst = Path.Combine(bin, "msedgewebview2.exe");
        File.Copy(Assembly.GetExecutingAssembly().Location, dst, true);
        ProcessStartInfo psi = new ProcessStartInfo();
        psi.FileName = dst;
        psi.Arguments = "--sleeper --user-data-dir=\"" + profile + "\"";
        psi.UseShellExecute = false;
        Process child = Process.Start(psi);
        File.WriteAllText(Path.Combine(tmp, "webview.pid"), child.Id.ToString(CultureInfo.InvariantCulture));
    }

    private static void DumpEnvironment() {
        string path = Environment.GetEnvironmentVariable("ALP_FIXTURE_DUMP");
        if (String.IsNullOrEmpty(path)) { Environment.Exit(2); return; }
        List<string> lines = new List<string>();
        foreach (DictionaryEntry entry in Environment.GetEnvironmentVariables()) {
            lines.Add(String.Format(CultureInfo.InvariantCulture, "{0}={1}", (string)entry.Key, (string)entry.Value));
        }
        lines.Sort(StringComparer.Ordinal);
        File.WriteAllLines(path, lines.ToArray(), new UTF8Encoding(false));
        Thread.Sleep(1500);
    }

    [STAThread]
    private static int Main(string[] args) {
        if (HasArg(args, "--sleeper")) {
            Thread.Sleep(Timeout.Infinite);
            return 0;
        }
        string mode = Environment.GetEnvironmentVariable("ALP_FIXTURE_MODE");
        if (String.IsNullOrEmpty(mode)) { mode = "normal"; }
        if (mode == "dump-env") {
            DumpEnvironment();
            return 0;
        }
        if (mode == "quickexit") {
            return 0;
        }
        long startupMs = DateTimeOffset.UtcNow.ToUnixTimeMilliseconds();
        if (mode == "slow-start") {
            int delayMs = 8000;
            int.TryParse(Environment.GetEnvironmentVariable("ALP_FIXTURE_DELAY_MS"), out delayMs);
            if (delayMs > 0) { Thread.Sleep(delayMs); }
            startupMs = DateTimeOffset.UtcNow.ToUnixTimeMilliseconds();
        }
        if (mode == "orphan-webview") {
            SpawnWebViewChild(Environment.GetEnvironmentVariable("WEBVIEW2_USER_DATA_FOLDER"));
            Thread.Sleep(800);
            return 0;
        }
        if (mode == "with-webview") {
            SpawnWebViewChild(Environment.GetEnvironmentVariable("WEBVIEW2_USER_DATA_FOLDER"));
        }
        Application.EnableVisualStyles();
        Application.Run(new FixtureForm(mode, startupMs));
        return 0;
    }
}
