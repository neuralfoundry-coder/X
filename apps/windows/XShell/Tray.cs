// 알림 영역: X 아이콘 하나 + 모듈 위젯 (07 §6 상태 항목 호스트, specs/05 §7).
// 알림 영역은 글자를 직접 보일 수 없어 위젯을 작은 그림으로 그린다. 전체 값은 도구 설명에 있다.
using System.Drawing;
using System.Drawing.Drawing2D;
using System.Drawing.Text;
using System.Runtime.InteropServices;
using Microsoft.UI.Dispatching;

namespace XShell;

public sealed class TrayView : IDisposable
{
    private const uint NIM_ADD = 0, NIM_MODIFY = 1, NIM_DELETE = 2, NIM_SETVERSION = 4;
    private const uint NIF_MESSAGE = 1, NIF_ICON = 2, NIF_TIP = 4, NIF_STATE = 8, NIF_SHOWTIP = 0x80, NIS_HIDDEN = 1;
    private const uint Message = Native.WM_APP + 1, NIN_SELECT = 0x400, NIN_KEYSELECT = 0x401;
    private const uint Main = 1;

    private sealed class Host(TrayView owner) : NativeWindow(Native.WS_EX_TOOLWINDOW)
    {
        private readonly uint created = Native.RegisterWindowMessageW("TaskbarCreated");

        protected override nint? OnMessage(uint msg, nint w, nint l)
        {
            // 탐색기가 다시 시작되면 아이콘을 모두 다시 올린다.
            if (msg == created) { owner.Readd(); return 0; }
            // 작업 표시줄의 밝고 어두움이 바뀌었을 수 있다.
            if (msg == Native.WM_SETTINGCHANGE) { owner.Redraw(); return null; }
            if (msg != Message) return null;
            owner.Clicked((uint)(l >> 16) & 0xFFFF, (uint)l & 0xFFFF, (short)w, (short)(w >> 16));
            return 0;
        }
    }

    private sealed class Item { public uint Number; public StatusItemVm Vm = new(); public nint Icon; }

    private readonly CoreBridge bridge;
    private readonly Host host;
    private readonly Dictionary<string, Item> widgets = [];
    private readonly Dictionary<string, ActionsVm> menus = [];
    private readonly DispatcherQueueTimer frames;
    private uint next = Main + 1;
    private StatusItemsVm vm = new() { MainVisible = true };
    private RunnerVm runner = new();
    private readonly Dictionary<string, nint[]> art = [];
    private nint mainIcon;
    private bool mainOwned;
    private int frame;

    public TrayView(CoreBridge bridge)
    {
        this.bridge = bridge;
        host = new Host(this);
        frames = DispatcherQueue.GetForCurrentThread().CreateTimer();
        frames.Tick += (_, _) => { frame++; ShowFrame(); };
        Notify(NIM_ADD, Main, 0, "X");
        DrawMain();
    }

    public void Dispose()
    {
        frames.Stop();
        Notify(NIM_DELETE, Main, 0, "");
        foreach (var w in widgets.Values) Remove(w);
        widgets.Clear();
        host.Dispose();
    }

    // ── 뷰 모델 ──

    public void Apply(ActionsVm m) => menus[m.Target] = m;

    public void Apply(RunnerVm r)
    {
        runner = r;
        DrawMain();
    }

    public void Apply(StatusItemsVm items)
    {
        vm = items;
        DrawMain();
        var ids = items.Items.Select(i => i.Id).ToHashSet();
        foreach (var id in widgets.Keys.Where(k => !ids.Contains(k)).ToList())
        {
            Remove(widgets[id]);
            widgets.Remove(id);
        }
        // 놓이는 순서는 사용자가 끌어서 정한다. 만든 순서만 지킨다.
        foreach (var i in items.Items)
        {
            if (!widgets.TryGetValue(i.Id, out var w))
            {
                w = widgets[i.Id] = new Item { Number = next++, Vm = i };
                Draw(w, NIM_ADD);
            }
            // 레코드의 배열은 참조로 비교돼 그래프는 늘 다시 그린다.
            else if (w.Vm != i)
            {
                w.Vm = i;
                Draw(w, NIM_MODIFY);
            }
        }
    }

    private void Readd()
    {
        Notify(NIM_ADD, Main, mainIcon, Tip);
        foreach (var w in widgets.Values) Draw(w, NIM_ADD);
    }

    private void Redraw()
    {
        DrawMain();
        foreach (var w in widgets.Values) Draw(w, NIM_MODIFY);
    }

    private string Tip => vm.MainBadge.Length > 0 ? $"X · {vm.MainBadge}" : "X";

    // ── 클릭 ──

    private void Clicked(uint number, uint what, int x, int y)
    {
        var item = widgets.FirstOrDefault(w => w.Value.Number == number);
        if (what is NIN_SELECT or NIN_KEYSELECT)
        {
            if (number == Main)
            {
                // 패널은 포커스를 잃어 방금 닫혔다. 같은 클릭으로 다시 열지 않는다.
                if (Environment.TickCount64 - PanelView.ClosedAt > 300) bridge.Invoke("command.panel.toggle", "{}", "panel");
            }
            else if (item.Value is { Vm.Command.Length: > 0 } w) bridge.Invoke(w.Vm.Command, w.Vm.ArgsJson, "panel");
        }
        else if (what == Native.WM_CONTEXTMENU)
        {
            if (number == Main)
                Menu(x, y, [
                    (Strings.Palette, false, () => bridge.Invoke("launcher.palette.toggle", "{}", "panel")),
                    (Strings.Settings, false, () => bridge.Invoke("settings.window.open", "{}", "panel")),
                    ("", false, null),
                    (Strings.Resume, false, () => bridge.Invoke("input.transform.resume", "{}", "panel")),
                    ("", false, null),
                    (Strings.Quit, false, () => bridge.Invoke("settings.app.quit", "{}", "panel", confirmed: true)),
                ]);
            else if (item.Key is not null && menus.TryGetValue(item.Key, out var m))
                Menu(x, y, [.. m.Items.Select(a => (a.Label, a.Selected, (Action?)(() => bridge.Invoke(a.Command, a.ArgsJson, "panel"))))]);
        }
    }

    private void Menu(int x, int y, (string Label, bool Checked, Action? Run)[] items)
    {
        var menu = Native.CreatePopupMenu();
        for (var i = 0; i < items.Length; i++)
            // MF_SEPARATOR = 0x800, MF_CHECKED = 8
            Native.AppendMenuW(menu, items[i].Run is null ? 0x800u : items[i].Checked ? 8u : 0u, i + 1, items[i].Label.Replace("&", "&&"));
        // 앞으로 나오지 않으면 바깥을 눌러도 메뉴가 닫히지 않는다.
        Native.SetForegroundWindow(host.Hwnd);
        // TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON
        var picked = Native.TrackPopupMenuEx(menu, 0x100 | 0x80 | 0x2, x, y, host.Hwnd, 0);
        Native.DestroyMenu(menu);
        if (picked > 0) items[picked - 1].Run?.Invoke();
    }

    // ── 그리기 ──

    private void Notify(uint op, uint number, nint icon, string tip, bool visible = true)
    {
        var d = new Native.NOTIFYICONDATA
        {
            Size = Marshal.SizeOf<Native.NOTIFYICONDATA>(), Hwnd = host.Hwnd, Id = number,
            Flags = NIF_MESSAGE | NIF_TIP | NIF_SHOWTIP | NIF_STATE | (icon != 0 ? NIF_ICON : 0),
            CallbackMessage = Message, Icon = icon, Tip = tip.Length > 127 ? tip[..127] : tip,
            State = visible ? 0 : NIS_HIDDEN, StateMask = NIS_HIDDEN, Info = "", InfoTitle = "",
        };
        Native.Shell_NotifyIconW(op, ref d);
        if (op != NIM_ADD) return;
        d.Version = 4;
        Native.Shell_NotifyIconW(NIM_SETVERSION, ref d);
    }

    private void Remove(Item w)
    {
        Notify(NIM_DELETE, w.Number, 0, "");
        if (w.Icon != 0) Native.DestroyIcon(w.Icon);
        w.Icon = 0;
    }

    private void Draw(Item w, uint op)
    {
        var old = w.Icon;
        w.Icon = TrayArt.Widget(w.Vm);
        Notify(op, w.Number, w.Icon, w.Vm.Tooltip.Length > 0 ? w.Vm.Tooltip : w.Vm.Text);
        if (old != 0) Native.DestroyIcon(old);
    }

    /// 애니메이션은 평소 아이콘 자리에만 나온다. 경고나 "깨어 있음" 표시가 먼저다.
    private void DrawMain()
    {
        var name = vm.MainIcon.Length > 0 ? vm.MainIcon : "icon.x";
        // 숨겼으면 돌리지 않는다 (FR-MON-084).
        if (runner.Active && !runner.Still && name == "icon.x" && vm.MainVisible && runner.Fps > 0)
        {
            frames.Interval = TimeSpan.FromSeconds(1 / Math.Clamp(runner.Fps, 0.5, 30));
            if (!frames.IsRunning) frames.Start();
            ShowFrame();
            return;
        }
        frames.Stop();
        SetMain(runner.Active && name == "icon.x" ? TrayArt.RunnerStill(runner.Character, runner.Load) : TrayArt.Glyph(name), owned: true);
    }

    /// 프레임은 캐릭터마다 한 번만 그려 둔다.
    private void ShowFrame()
    {
        var key = $"{runner.Character}/{TrayArt.DarkTaskbar}/{TrayArt.Side}";
        if (!art.TryGetValue(key, out var f)) f = art[key] = TrayArt.RunnerFrames(runner.Character);
        SetMain(f[frame % f.Length], owned: false);
    }

    private void SetMain(nint icon, bool owned)
    {
        var (old, had) = (mainIcon, mainOwned);
        (mainIcon, mainOwned) = (icon, owned);
        Notify(NIM_MODIFY, Main, icon, Tip, vm.MainVisible);
        if (had && old != 0) Native.DestroyIcon(old);
    }
}

/// 알림 영역 그림. 모두 이 파일의 도형과 시스템 글꼴로 만든다 (FR-MON-082).
internal static class TrayArt
{
    /// SM_CXSMICON. 작업 표시줄이 있는 주 화면의 배율을 따른다.
    public static int Side
    {
        get
        {
            Native.GetDpiForMonitor(Native.MonitorFromPoint(default, 1), 0, out var dpi, out _);
            return Math.Max(Native.GetSystemMetricsForDpi(49, dpi == 0 ? 96 : dpi), 16);
        }
    }

    /// 작업 표시줄의 밝고 어두움은 앱과 따로 정한다.
    public static bool DarkTaskbar =>
        Microsoft.Win32.Registry.GetValue(@"HKEY_CURRENT_USER\Software\Microsoft\Windows\CurrentVersion\Themes\Personalize", "SystemUsesLightTheme", 0) is not 1;

    private static Color Ink(string level = "normal")
    {
        if (level is not ("warning" or "critical")) return DarkTaskbar ? Color.White : Color.Black;
        var c = Tokens.Color(level == "critical" ? "color.status.critical" : "color.status.warning");
        return Color.FromArgb(c.A, c.R, c.G, c.B);
    }

    private static nint Icon(Action<Graphics, float> body)
    {
        var s = Side;
        using var b = new Bitmap(s, s);
        using (var g = Graphics.FromImage(b))
        {
            g.SmoothingMode = SmoothingMode.AntiAlias;
            g.TextRenderingHint = TextRenderingHint.AntiAliasGridFit;
            body(g, s);
        }
        return b.GetHicon();
    }

    public static nint Glyph(string name) => Icon((g, s) => DrawGlyph(g, name, Ink(), new RectangleF(0, 0, s, s)));

    public static void DrawGlyph(Graphics g, string name, Color ink, RectangleF at)
    {
        using var font = new Font(Icons.Font, at.Height * 0.82f, GraphicsUnit.Pixel);
        using var brush = new SolidBrush(ink);
        using var center = new StringFormat(StringFormat.GenericTypographic) { Alignment = StringAlignment.Center, LineAlignment = StringAlignment.Center };
        g.DrawString(Icons.Glyph(name), font, brush, at, center);
    }

    public static nint Widget(StatusItemVm vm) => Icon((g, s) =>
    {
        var ink = Ink(vm.Level);
        using var brush = new SolidBrush(ink);
        switch (vm.Style)
        {
            case "sparkline" when vm.Series.Length > 0:
                var v = vm.Series.TakeLast((int)s).ToArray();
                var pts = v.Select((y, i) => new PointF(i * s / Math.Max(v.Length - 1, 1), 1 + (1 - Math.Clamp(y, 0, 1)) * (s - 2))).ToArray();
                using (var pen = new Pen(ink, Math.Max(s / 13, 1)))
                    if (pts.Length > 1) g.DrawLines(pen, pts);
                break;
            case "bar":
                var h = Math.Clamp(vm.Fraction ?? 0, 0, 1) * (s - 2);
                using (var faint = new SolidBrush(Color.FromArgb(70, ink))) g.FillRectangle(faint, s / 4, 1, s / 2, s - 2);
                g.FillRectangle(brush, s / 4, s - 1 - h, s / 2, h);
                break;
            case "icon":
                DrawGlyph(g, vm.Icon, ink, new RectangleF(0, 0, s, s));
                break;
            default:
                string[] lines = vm.Text2.Length > 0 ? [vm.Text, vm.Text2] : [vm.Text];
                for (var i = 0; i < lines.Length; i++) Fit(g, lines[i], brush, new RectangleF(0, i * s / lines.Length, s, s / lines.Length));
                break;
        }
    });

    /// 칸에 들어갈 때까지 글자를 줄인다.
    private static void Fit(Graphics g, string text, Brush brush, RectangleF at)
    {
        if (text.Length == 0) return;
        using var f = new StringFormat(StringFormat.GenericTypographic) { Alignment = StringAlignment.Center, LineAlignment = StringAlignment.Center };
        f.FormatFlags |= StringFormatFlags.NoWrap;
        var size = at.Height;
        for (; size > 5; size -= 0.5f)
        {
            using var probe = new Font("Segoe UI", size, FontStyle.Bold, GraphicsUnit.Pixel);
            if (g.MeasureString(text, probe, PointF.Empty, f).Width <= at.Width) break;
        }
        using var font = new Font("Segoe UI", size, FontStyle.Bold, GraphicsUnit.Pixel);
        g.DrawString(text, font, brush, at, f);
    }

    // ── 부하 애니메이션 (specs/05 §4.8). 18×18 칸에 아래쪽이 0인 좌표로 그린다. ──

    public static nint[] RunnerFrames(string character)
    {
        var n = character == "orbit" ? 12 : 8;
        return [.. Enumerable.Range(0, n).Select(i => Icon((g, s) => { Flip(g, s); Runner(g, character, (float)i / n); }))];
    }

    /// 움직이지 않는 그림: 밑에 부하 막대만 있다 (FR-MON-084).
    public static nint RunnerStill(string character, float load) => Icon((g, s) =>
    {
        Flip(g, s);
        var state = g.Save();
        g.TranslateTransform(2.5f, 5);
        g.ScaleTransform(0.72f, 0.72f);
        Runner(g, character, 0);
        g.Restore(state);
        using var faint = new SolidBrush(Color.FromArgb(77, Ink()));
        using var full = new SolidBrush(Ink());
        g.FillRectangle(faint, 2, 1, 14, 3);
        g.FillRectangle(full, 2, 1, 14 * Math.Clamp(load, 0, 1), 3);
    });

    private static void Flip(Graphics g, float s)
    {
        g.TranslateTransform(0, s);
        g.ScaleTransform(s / 18, -s / 18);
    }

    private static void Runner(Graphics g, string character, float t)
    {
        using var ink = new SolidBrush(Ink());
        switch (character)
        {
            case "hopper":
                // 땅에서 눌렸다가 튀어 오르는 방울.
                float y = 4 * t * (1 - t), squash = Math.Max(0, 1 - y * 4), w = 8 + 3 * squash, h = 8 - 3 * squash;
                g.FillEllipse(ink, 9 - w / 2, 3 + y * 6, w, h);
                g.FillRectangle(ink, 4 + 2.5f * y, 1, 10 - 5 * y, 1);
                break;
            case "orbit":
                // 고리를 따라 도는 점.
                using (var pen = new Pen(Ink(), 1.2f)) g.DrawEllipse(pen, 3.5f, 3.5f, 11, 11);
                g.FillEllipse(ink, 7.5f, 7.5f, 3, 3);
                var a = -2 * MathF.PI * t + MathF.PI / 2;
                g.FillEllipse(ink, 9 + 5.5f * MathF.Cos(a) - 2.4f, 9 + 5.5f * MathF.Sin(a) - 2.4f, 4.8f, 4.8f);
                break;
            default:
                // 모서리로 서며 굴러가는 네모. 1/4바퀴마다 같은 모양이라 끊김 없이 이어진다.
                const float side = 8.5f;
                var r = t * MathF.PI / 2;
                var state = g.Save();
                g.TranslateTransform(9, 2.6f + side / 2 * (MathF.Cos(r) + MathF.Sin(r)));
                g.RotateTransform(-t * 90);
                using (var p = Rounded(new RectangleF(-side / 2, -side / 2, side, side), 1.6f)) g.FillPath(ink, p);
                g.Restore(state);
                for (var i = 0; i < 3; i++)
                {
                    var x = i * 6 + 6 * (1 - t);
                    if (x < 18) g.FillRectangle(ink, x, 1, Math.Min(3, 18 - x), 1);
                }
                break;
        }
    }

    public static GraphicsPath Rounded(RectangleF r, float radius)
    {
        var d = Math.Min(radius * 2, Math.Min(r.Width, r.Height));
        var p = new GraphicsPath();
        if (d <= 0) { p.AddRectangle(r); return p; }
        p.AddArc(r.X, r.Y, d, d, 180, 90);
        p.AddArc(r.Right - d, r.Y, d, d, 270, 90);
        p.AddArc(r.Right - d, r.Bottom - d, d, d, 0, 90);
        p.AddArc(r.X, r.Bottom - d, d, d, 90, 90);
        p.CloseFigure();
        return p;
    }
}
