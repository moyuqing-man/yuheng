// 图铸 ATLAS-4 桌面启动器：双击即用，不弹命令行窗口，常驻托盘。
// 编译见 pack.ps1（csc /target:winexe /win32icon:...）
using System;
using System.Diagnostics;
using System.Drawing;
using System.IO;
using System.Net;
using System.Threading;
using System.Windows.Forms;

internal static class Program
{
    private const string Url = "http://127.0.0.1:7420/";
    private static NotifyIcon _tray;
    private static Process _daemon;
    private static string _root;

    [STAThread]
    private static void Main()
    {
        bool created;
        using (var mutex = new Mutex(true, "TuzhuAtlas4Launcher", out created))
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
                    Fail("找不到 tuzhu.exe。\r\n\r\n先编译一次：\r\ncd /d \"" + _root + "\\tuzhu-daemon\"\r\npowershell -ExecutionPolicy Bypass -File build.ps1");
                    return;
                }
                var psi = new ProcessStartInfo(exe, "serve --port 7420 --root \"" + _root + "\"");
                psi.UseShellExecute = false;
                psi.CreateNoWindow = true;
                psi.WorkingDirectory = _root;
                // 数据放项目内，和 start.cmd 保持一致：换机器/换用户都不会丢会话
                try
                {
                    Directory.CreateDirectory(Path.Combine(_root, "runs"));
                    psi.EnvironmentVariables["TUZHU_DB"] = Path.Combine(_root, "runs", "tuzhu.db");
                }
                catch { /* 只读目录时退回默认位置 */ }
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
                    Fail("内核 20 秒内没起来。\r\n\r\n常见原因：\r\n- 端口 7420 被别的程序占用\r\n- tuzhu.exe 启动时报错（先在命令行跑一次看输出）");
                    return;
                }
            }

            SetupTray();
            OpenBrowser();
            Application.Run();
        }
    }

    private static string FindRoot()
    {
        var dir = new DirectoryInfo(AppDomain.CurrentDomain.BaseDirectory);
        for (int i = 0; i < 4 && dir != null; i++)
        {
            if (File.Exists(Path.Combine(dir.FullName, @"ui\app\index.html"))) return dir.FullName.TrimEnd('\\');
            dir = dir.Parent;
        }
        return null;
    }

    private static string FindDaemon()
    {
        string[] candidates =
        {
            Path.Combine(_root, "tuzhu.exe"),
            Path.Combine(_root, @"tuzhu-daemon\target\release\tuzhu.exe"),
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
                return resp.StatusCode == HttpStatusCode.OK;
        }
        catch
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
            Text = "图铸 ATLAS-4 本地交付内核",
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

        _tray.ShowBalloonTip(3000, "图铸 ATLAS-4", "内核已在运行，双击图标可打开界面。", ToolTipIcon.Info);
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
        MessageBox.Show(msg, "图铸 ATLAS-4", MessageBoxButtons.OK, MessageBoxIcon.Error);
    }
}
