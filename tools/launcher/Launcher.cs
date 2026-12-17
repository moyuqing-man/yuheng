// 玉衡 YUHENG 桌面启动器：双击即用，不弹命令行窗口，常驻托盘。
// 编译见 pack.ps1（csc /target:winexe /win32icon:...）
using System;
using System.Collections.Generic;
using System.Diagnostics;
using System.Drawing;
using System.IO;
using System.Net;
using System.Threading;
using System.Web.Script.Serialization;
using System.Windows.Forms;

internal static class Program
{
    private const string Url = "http://127.0.0.1:7420/";
    private static NotifyIcon _tray;
    private static Process _daemon;
    private static string _root;
    private static string _dbNotice;
    private static bool _dbFallback;

    [STAThread]
    private static void Main()
    {
        bool created;
        using (var mutex = new Mutex(true, "YuhengLauncher", out created))
        {
            if (!created)
            {
                // 已经有一个实例在托盘里，直接打开界面
                OpenBrowser();
                return;
            }

            _root = FindRoot();
            if (_root == null)
            {
                Fail("找不到项目目录。\r\n\r\n启动器要和 ui\\app\\index.html 放在同一个项目里。");
                return;
            }

            if (!Healthy())
            {
                string exe = FindDaemon();
                if (exe == null)
                {
                    Fail("找不到 yuheng.exe。\r\n\r\n先编译一次：\r\ncd /d \"" + _root + "\\yuheng-daemon\"\r\npowershell -ExecutionPolicy Bypass -File build.ps1");
                    return;
                }
                var psi = new ProcessStartInfo(exe, "serve --port 7420 --root \"" + _root + "\"");
                psi.UseShellExecute = false;
                psi.CreateNoWindow = true;
                psi.WorkingDirectory = _root;
                // 与 start.cmd 相同：优先项目内 runs\yuheng.db；不可写时显式回退。
                string dbPath = SelectDatabasePath(_root);
                if (dbPath != null)
                {
                    psi.EnvironmentVariables["YUHENG_DB"] = dbPath;
                }
                else
                {
                    _dbFallback = true;
                    _dbNotice = "SQLite: no writable project/user/temp directory; kernel will report open errors.";
                }
                try
                {
                    _daemon = Process.Start(psi);
                }
                catch (Exception e)
                {
                    Fail("启动内核失败：" + e.Message);
                    return;
                }
                for (int i = 0; i < 40 && !Healthy(); i++) Thread.Sleep(500);
                if (!Healthy())
                {
                    string detail = _daemon != null && !_daemon.HasExited
                        ? "\r\n\r\n内核进程仍在运行，但 /health 未通过；请查看内核日志，或从命令行运行 start.cmd 查看输出。"
                        : "";
                    string dbDetail = _dbNotice != null ? "\r\n\r\n" + _dbNotice : "";
                    Fail("内核 20 秒内没起来。\r\n\r\n常见原因：\r\n- 端口 7420 被其他程序占用（netstat 只能证明端口占用，不能证明是玉衡）\r\n- yuheng.exe 启动时报错（先在命令行跑一次看输出）" + detail + dbDetail);
                    return;
                }
            }

            SetupTray();
            if (_dbFallback)
            {
                _tray.ShowBalloonTip(5000, "玉衡 YUHENG", _dbNotice, ToolTipIcon.Warning);
            }
            OpenBrowser();
            Application.Run();
        }
    }

    private static string FindRoot()
    {
        return FindRootFrom(AppDomain.CurrentDomain.BaseDirectory);
    }

    internal sealed class RootCandidate
    {
        public string Path;
        public int Distance;
        public int Score;
    }

    // Keep this pure and path-based so tools/tests/test_launcher_root.py can
    // exercise real temporary directory layouts through csc-compiled code.
    internal static string SelectRoot(List<RootCandidate> candidates, string baseDir)
    {
        if (candidates == null || candidates.Count == 0) return null;

        string stageRoot = FindStageRoot(baseDir);
        if (stageRoot != null)
        {
            // Only the stage directory and its descendants belong to this
            // release boundary. Parent dist/ and the dev repo are excluded.
            RootCandidate stage = null;
            RootCandidate nearestInsideStage = null;
            foreach (RootCandidate item in candidates)
            {
                if (!IsSameOrDescendant(stageRoot, item.Path)) continue;
                if (nearestInsideStage == null || item.Distance < nearestInsideStage.Distance)
                    nearestInsideStage = item;
                if (string.Equals(item.Path, stageRoot, StringComparison.OrdinalIgnoreCase) &&
                    File.Exists(Path.Combine(item.Path, @"ui\app\index.html")))
                    stage = item;
            }
            if (stage != null) return stage.Path;
            if (nearestInsideStage != null) return nearestInsideStage.Path;
            return null;
        }

        // A normal portable package has start.cmd at its launch root. Stop at
        // the nearest explicit boundary instead of discovering a parent repo.
        RootCandidate startBoundary = null;
        foreach (RootCandidate item in candidates)
        {
            if (item.Distance <= 2 && !IsBuildOutputPath(item.Path) &&
                File.Exists(Path.Combine(item.Path, "start.cmd")) &&
                (startBoundary == null || item.Distance < startBoundary.Distance))
                startBoundary = item;
        }
        if (startBoundary != null) return startBoundary.Path;

        RootCandidate nearest = null;
        foreach (RootCandidate item in candidates)
        {
            if (nearest == null || item.Distance < nearest.Distance) nearest = item;
        }

        if (IsBuildOutputPath(nearest.Path))
        {
            // Copied UI and output/ under target/ must not masquerade as the
            // development root. Prefer the nearest non-build marked ancestor;
            // an outer repository's stronger score must not cross a nested
            // source/project boundary.
            RootCandidate buildAncestor = SelectBestMarkedAncestor(candidates, nearest);
            if (buildAncestor != null) return buildAncestor.Path;
        }
        else
        {
            // Ordinary projects: select the nearest marked candidate,
            // regardless of stronger markers further up.
            RootCandidate nearestMarked = null;
            foreach (RootCandidate item in candidates)
            {
                if (item.Score <= 0) continue;
                if (nearestMarked == null || item.Distance < nearestMarked.Distance)
                    nearestMarked = item;
            }
            if (nearestMarked != null) return nearestMarked.Path;
        }

        // Preserve the original four-level nearest-UI fallback when no
        // candidate has a project marker.
        RootCandidate original = null;
        foreach (RootCandidate item in candidates)
        {
            if (item.Distance >= 4) continue;
            if (original == null || item.Distance < original.Distance) original = item;
        }
        return original != null ? original.Path : null;
    }

    private static RootCandidate SelectBestMarkedAncestor(
        List<RootCandidate> candidates, RootCandidate nearest)
    {
        RootCandidate best = null;
        foreach (RootCandidate item in candidates)
        {
            if (item.Distance <= nearest.Distance || item.Score <= 0) continue;
            if (IsBuildOutputPath(item.Path)) continue;
            if (best == null || item.Distance < best.Distance) best = item;
        }
        return best;
    }

    private static string TrimDirectoryRoot(string path)
    {
        if (string.IsNullOrEmpty(path)) return path;
        string trimmed = path.TrimEnd(Path.DirectorySeparatorChar);
        // Do not turn "C:\" into the drive-relative "C:".
        if (trimmed.Length == 2 && trimmed[1] == ':') return path;
        return trimmed;
    }

    private static string FindRootFrom(string baseDir)
    {
        if (string.IsNullOrEmpty(baseDir)) return null;
        DirectoryInfo start;
        try { start = new DirectoryInfo(Path.GetFullPath(baseDir)); }
        catch { return null; }

        var candidates = new List<RootCandidate>();
        DirectoryInfo dir = start;
        for (int distance = 0; distance < 8 && dir != null; distance++)
        {
            string full = TrimDirectoryRoot(dir.FullName);
            if (File.Exists(Path.Combine(dir.FullName, @"ui\app\index.html")))
            {
                var candidate = new RootCandidate
                {
                    Path = full,
                    Distance = distance,
                    Score = RootScore(dir.FullName),
                };
                candidates.Add(candidate);
            }
            dir = dir.Parent;
        }
        return SelectRoot(candidates, TrimDirectoryRoot(start.FullName));
    }

    private static bool IsBuildOutputPath(string dir)
    {
        try
        {
            var current = new DirectoryInfo(Path.GetFullPath(dir));
            for (int i = 0; i < 4 && current != null; i++)
            {
                if (string.Equals(current.Name, "target", StringComparison.OrdinalIgnoreCase))
                    return true;
                if ((string.Equals(current.Name, "release", StringComparison.OrdinalIgnoreCase) ||
                     string.Equals(current.Name, "debug", StringComparison.OrdinalIgnoreCase)) &&
                    current.Parent != null &&
                    string.Equals(current.Parent.Name, "target", StringComparison.OrdinalIgnoreCase))
                    return true;
                current = current.Parent;
            }
        }
        catch { }
        return false;
    }

    private static int RootScore(string dir)
    {
        int score = 0;
        // Source-control and daemon markers identify the development project
        // itself; they must outweigh a lone output/ copied into target/release.
        if (Directory.Exists(Path.Combine(dir, ".git"))) score += 4;
        if (Directory.Exists(Path.Combine(dir, "yuheng-daemon"))) score += 4;
        if (Directory.Exists(Path.Combine(dir, "deliverables"))) score += 2;
        if (Directory.Exists(Path.Combine(dir, "output"))) score += 1;
        return score;
    }

    private static string FindStageRoot(string baseDir)
    {
        try
        {
            var dir = new DirectoryInfo(Path.GetFullPath(baseDir));
            for (int i = 0; i < 8 && dir != null; i++)
            {
                if (string.Equals(dir.Name, "stage", StringComparison.OrdinalIgnoreCase) &&
                    dir.Parent != null &&
                    string.Equals(dir.Parent.Name, "dist", StringComparison.OrdinalIgnoreCase))
                    return TrimDirectoryRoot(dir.FullName);
                dir = dir.Parent;
            }
        }
        catch { }
        return null;
    }

    private static bool IsSameOrDescendant(string ancestor, string path)
    {
        try
        {
            string fullAncestor = TrimDirectoryRoot(Path.GetFullPath(ancestor));
            string fullPath = TrimDirectoryRoot(Path.GetFullPath(path));
            if (string.Equals(fullAncestor, fullPath, StringComparison.OrdinalIgnoreCase))
                return true;
            string prefix = fullAncestor.EndsWith(Path.DirectorySeparatorChar.ToString(),
                StringComparison.Ordinal)
                ? fullAncestor
                : fullAncestor + Path.DirectorySeparatorChar;
            return fullPath.StartsWith(prefix, StringComparison.OrdinalIgnoreCase);
        }
        catch { return false; }
    }

    internal static string SelectDatabasePath(string root)
    {
        return SelectDatabasePath(root,
            Environment.GetFolderPath(Environment.SpecialFolder.LocalApplicationData),
            Path.GetTempPath());
    }

    internal static string SelectDatabasePath(string root, string local, string temp)
    {
        var candidates = new List<string>
        {
            Path.Combine(root, "runs"),
            string.IsNullOrEmpty(local) ? null : Path.Combine(local, "yuheng"),
            string.IsNullOrEmpty(temp) ? null : Path.Combine(temp, "yuheng"),
        };
        for (int i = 0; i < candidates.Count; i++)
        {
            string dir = candidates[i];
            if (string.IsNullOrEmpty(dir)) continue;
            try
            {
                Directory.CreateDirectory(dir);
                string probe = Path.Combine(dir, ".launcher-write-test-" +
                    Process.GetCurrentProcess().Id + "-" + Guid.NewGuid().ToString("N"));
                using (var stream = new FileStream(probe, FileMode.CreateNew,
                    FileAccess.Write, FileShare.None))
                {
                    stream.WriteByte((byte)'x');
                }
                File.Delete(probe);
                string db = Path.Combine(dir, "yuheng.db");
                if (i > 0)
                {
                    _dbFallback = true;
                    _dbNotice = "Project runs\\yuheng.db is not writable; using fallback: " + db;
                }
                else
                {
                    _dbFallback = false;
                    _dbNotice = null;
                }
                return db;
            }
            catch { /* try the next explicit location */ }
        }
        return null;
    }

    private static string FindDaemon()
    {
        string[] candidates =
        {
            Path.Combine(_root, "yuheng.exe"),
            Path.Combine(_root, @"yuheng-daemon\target\release\yuheng.exe"),
        };
        foreach (var c in candidates)
            if (File.Exists(c)) return c;
        return null;
    }

    private static bool Healthy()
    {
        try
        {
            var req = (HttpWebRequest)WebRequest.Create(Url + "health");
            req.Timeout = 800;
            req.Method = "GET";
            using (var resp = (HttpWebResponse)req.GetResponse())
            {
                if (resp.StatusCode != HttpStatusCode.OK) return false;
                using (var reader = new StreamReader(resp.GetResponseStream()))
                    return IsYuhengHealthJson(reader.ReadToEnd());
            }
        }
        catch
        {
            return false;
        }
    }

    internal static bool IsYuhengHealthJson(string body)
    {
        if (string.IsNullOrEmpty(body)) return false;
        try
        {
            var serializer = new JavaScriptSerializer();
            var value = serializer.DeserializeObject(body) as Dictionary<string, object>;
            if (value == null) return false;
            object ok;
            object name;
            return value.TryGetValue("ok", out ok) && ok is bool && (bool)ok &&
                value.TryGetValue("name", out name) &&
                name as string == "yuheng-daemon";
        }
        catch (ArgumentException)
        {
            return false;
        }
        catch (InvalidOperationException)
        {
            return false;
        }
    }

    private static void SetupTray()
    {
        var icon = Icon.ExtractAssociatedIcon(Application.ExecutablePath);
        _tray = new NotifyIcon
        {
            Icon = icon,
            Text = "玉衡 YUHENG 本地工程内核",
            Visible = true,
        };
        _tray.DoubleClick += delegate { OpenBrowser(); };

        var menu = new ContextMenuStrip();
        menu.Items.Add("打开界面", null, delegate { OpenBrowser(); });
        menu.Items.Add("打开数据目录", null, delegate
        {
            try { Process.Start("explorer.exe", _root); } catch { }
        });
        menu.Items.Add(new ToolStripSeparator());
        menu.Items.Add("停止并退出", null, delegate { Quit(); });
        _tray.ContextMenuStrip = menu;

        _tray.ShowBalloonTip(3000, "玉衡 YUHENG", "内核已在运行，双击图标可打开界面。", ToolTipIcon.Info);
    }

    private static void OpenBrowser()
    {
        try { Process.Start(Url); } catch (Exception e) { Fail("打开浏览器失败：" + e.Message); }
    }

    private static void Quit()
    {
        try
        {
            if (_daemon != null && !_daemon.HasExited) _daemon.Kill();
        }
        catch { }
        if (_tray != null)
        {
            _tray.Visible = false;
            _tray.Dispose();
        }
        Application.Exit();
    }

    private static void Fail(string msg)
    {
        MessageBox.Show(msg, "玉衡 YUHENG", MessageBoxButtons.OK, MessageBoxIcon.Error);
    }
}
