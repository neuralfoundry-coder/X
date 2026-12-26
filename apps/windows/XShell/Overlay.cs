// 화면 위에 그리는 것들 (specs/02 §7): 놓을 자리 미리보기, 방사형 메뉴, 격자 편집기, 한 번 묻는 질문.
// 코어가 미리 계산한 표를 포인터와 대조해 그리고, 고른 것을 표에 적힌 커맨드로 돌려준다.
using System.Diagnostics;
using System.Drawing;
using System.Drawing.Drawing2D;
using System.Text.Json;
using Microsoft.UI.Dispatching;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Automation;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Input;
using Windows.System;
using DispatcherQueue = Microsoft.UI.Dispatching.DispatcherQueue;
using DispatcherQueueTimer = Microsoft.UI.Dispatching.DispatcherQueueTimer;

namespace XShell;

/// 화면에 무언가 떠 있는 동안만 도는 프레임 시계.
internal sealed class Ticker
{
    private readonly DispatcherQueueTimer timer = DispatcherQueue.GetForCurrentThread().CreateTimer();

    public Ticker(Action tick)
    {
        timer.Interval = TimeSpan.FromMilliseconds(8);
        timer.Tick += (_, _) => tick();
    }

    public void Start() { if (!timer.IsRunning) timer.Start(); }
    public void Stop() => timer.Stop();
}

internal static class Paint
{
    public static Color Of(Windows.UI.Color c, double alpha = 1) => Color.FromArgb((int)(c.A * Math.Clamp(alpha, 0, 1)), c.R, c.G, c.B);

    public static Bitmap Box(Size size, double alpha, double scale)
    {
        var b = LayeredWindow.Canvas(size.Width, size.Height);
        using var g = Graphics.FromImage(b);
        g.SmoothingMode = SmoothingMode.AntiAlias;
        var line = (float)(Tokens.Get("overlay.border") * scale);
        using var path = TrayArt.Rounded(new RectangleF(line / 2, line / 2, size.Width - line, size.Height - line), (float)(Tokens.Get("overlay.radius") * scale));
        using var fill = new SolidBrush(Of(Ui.Accent, alpha));
        using var pen = new Pen(Of(Ui.Accent), line);
        g.FillPath(fill, path);
        g.DrawPath(pen, path);
        return b;
    }
}

/// 미리보기 표시. 드래그 스냅과 방사형 메뉴가 함께 쓴다. 클릭을 통과시키고 화면 내용을 읽지 않는다.
/// 창을 옮기며 키우지 않고 새 자리에서 투명도만 바꾼다.
internal sealed class PreviewHost
{
    private readonly LayeredWindow box = new(clickThrough: true);
    private readonly List<LayeredWindow> outlines = [];
    private readonly Ticker ticker;
    private readonly Stopwatch clock = new();
    private Rectangle? target;
    private double from, to, ms, opacity;

    public PreviewHost() => ticker = new(Step);

    private static double Scale(Rectangle r) =>
        Native.Monitor(Native.MonitorFromPoint(new() { X = r.X + r.Width / 2, Y = r.Y + r.Height / 2 }, 2)).Scale;

    public void Show(RectVm rect, bool reduced)
    {
        var r = Native.ToPhysical(rect);
        if (target == r) return;
        var first = target is null;
        target = r;
        using var img = Paint.Box(r.Size, Tokens.Get("overlay.fill_alpha"), Scale(r));
        opacity = reduced ? 1 : 0;
        box.Present(img, r.Location, opacity);
        if (!reduced) Animate(1, Tokens.Get(first ? "overlay.enter_ms" : "overlay.move_ms"));
    }

    public void Hide()
    {
        if (target is null) return;
        target = null;
        Animate(0, Tokens.Get("overlay.exit_ms"));
    }

    private void Animate(double goal, double duration)
    {
        (from, to, ms) = (opacity, goal, duration);
        clock.Restart();
        ticker.Start();
    }

    private void Step()
    {
        var t = Math.Min(clock.Elapsed.TotalMilliseconds / Math.Max(ms, 1), 1);
        // ease-out
        opacity = from + (to - from) * (1 - (1 - t) * (1 - t));
        box.Fade(opacity);
        if (t < 1) return;
        ticker.Stop();
        if (to == 0) box.Hide();
    }

    public void Outlines(IEnumerable<RectVm> rects)
    {
        foreach (var w in outlines) w.Dispose();
        outlines.Clear();
        foreach (var r in rects.Select(Native.ToPhysical))
        {
            var w = new LayeredWindow(clickThrough: true);
            using var img = Paint.Box(r.Size, Tokens.Get("overlay.outline_alpha"), Scale(r));
            w.Present(img, r.Location);
            outlines.Add(w);
        }
    }
}

public sealed class OverlayHost
{
    private readonly CoreBridge bridge;
    private readonly PreviewHost preview = new();
    private readonly RadialMenu radial;
    private readonly GridEditor grid;
    private readonly Ticker ticker;
    private ZoneTableVm? table;
    private bool dragging, outlined;
    private OverlayZoneVm? shown;
    private (int Id, long Since)? candidate;

    public OverlayHost(CoreBridge bridge)
    {
        this.bridge = bridge;
        radial = new(bridge, preview);
        grid = new(bridge);
        ticker = new(Track);
    }

    public void Route(string kind, string json)
    {
        switch (kind)
        {
            case "overlay.zones": End(); table = Vm.Parse<ZoneTableVm>(json); break;
            case "overlay.session": Apply(Vm.Parse<DragSessionVm>(json)); break;
            case "overlay.radial": radial.Apply(Vm.Parse<RadialVm>(json)); break;
            case "overlay.grid": grid.Apply(Vm.Parse<GridEditorVm>(json)); break;
            case "overlay.prompt": Prompt(Vm.Parse<PromptVm>(json)); break;
        }
    }

    private void Apply(DragSessionVm vm)
    {
        if (vm.Generation != table?.Generation) { End(); return; }
        switch (vm.Phase)
        {
            case "begin":
                dragging = true;
                ticker.Start();
                break;
            case "release" when dragging:
                Track();
                var args = new Dictionary<string, object?> { ["generation"] = vm.Generation };
                if (shown is { } z) args["zone"] = z.Id;
                bridge.Invoke(shown?.Command ?? vm.Command, args, "hud");
                End();
                break;
            case "release": break;
            default: End(); break;
        }
    }

    private void End()
    {
        dragging = false;
        ticker.Stop();
        shown = null;
        candidate = null;
        preview.Hide();
        if (outlined) preview.Outlines([]);
        outlined = false;
    }

    /// 프레임마다: 포인터가 든 첫 영역. 코어를 부르지 않는다.
    private void Track()
    {
        if (!dragging || table is null) return;
        var (x, y) = Native.LogicalPointer();
        var modified = table.Modifiers.Length > 0 && table.Zones.Any(z => z.Layer == "modifier") && Native.Modifiers().IsSupersetOf(table.Modifiers);
        if (modified != outlined)
        {
            outlined = modified;
            preview.Outlines(modified ? table.Zones.Where(z => z.Outline).Select(z => z.Preview) : []);
        }
        var layer = modified ? "modifier" : "base";
        var hit = table.Zones.FirstOrDefault(z => z.Layer == layer
            && x >= z.Trigger.X && x < z.Trigger.X + z.Trigger.W && y >= z.Trigger.Y && y < z.Trigger.Y + z.Trigger.H);
        if (hit is null)
        {
            candidate = null;
            Clear();
            return;
        }
        if (candidate?.Id != hit.Id) candidate = (hit.Id, Environment.TickCount64);
        if (Environment.TickCount64 - candidate!.Value.Since < hit.DwellMs)
        {
            if (shown?.Id != hit.Id) Clear();
            return;
        }
        if (shown?.Id == hit.Id) return;
        shown = hit;
        preview.Show(hit.Preview, Ui.ReducedMotion(table.Motion));
    }

    private void Clear()
    {
        if (shown is null) return;
        shown = null;
        preview.Hide();
    }

    /// 하던 일을 끊지 않도록 앱을 활성화하지 않고 띄운다.
    private void Prompt(PromptVm vm)
    {
        if (!vm.Visible) return;
        Ask.Show(vm.Title, [vm.Body], [.. vm.Choices.Select(c => (c.Label, c.Detail, false))],
            (i, _) => { if (i >= 0) bridge.Invoke(vm.Choices[i].Command, vm.Choices[i].ArgsJson, "hud"); }, activate: false);
    }
}

/// 방사형 메뉴. 앞 창의 포커스를 뺏지 않으려고 활성화하지 않는다. Esc와 Enter는 떠 있는 동안만 상태를 읽는다.
internal sealed class RadialMenu
{
    private sealed class Surface(RadialMenu owner) : LayeredWindow(clickThrough: false)
    {
        protected override nint? OnMessage(uint msg, nint w, nint l)
        {
            switch (msg)
            {
                case Native.WM_LBUTTONDOWN: owner.Finish(owner.selected); return 0;
                case Native.WM_MOUSEWHEEL: owner.Resize((short)(w >> 16)); return 0;
                default: return null;
            }
        }
    }

    private const int VK_RETURN = 0x0D, VK_ESCAPE = 0x1B;
    private readonly CoreBridge bridge;
    private readonly PreviewHost host;
    private readonly Surface surface;
    private readonly Ticker ticker;
    private RadialVm vm = new();
    private (int X, int Y) center;
    private int? selected;
    private int wheel;
    private bool open;
    /// 열 때 누르고 있던 수식키. 비어 있으면 클릭으로 고른다.
    private HashSet<string> held = [];

    public RadialMenu(CoreBridge bridge, PreviewHost host)
    {
        (this.bridge, this.host) = (bridge, host);
        surface = new(this);
        ticker = new(Track);
    }

    public void Apply(RadialVm next)
    {
        if (!next.Visible) { Close(); return; }
        var again = open && next.Generation == vm.Generation;
        vm = next;
        // 크기만 바뀐 것이면 메뉴는 그대로 두고 미리보기만 새로 그린다.
        if (again)
        {
            if (vm.Commit) Finish(selected);
            else Preview();
            return;
        }
        Close();
        selected = null;
        wheel = 0;
        center = Native.LogicalPointer();
        held = vm.Hold ? Native.Modifiers() : [];
        // 전에 눌린 기록을 비운다.
        Native.GetAsyncKeyState(VK_RETURN);
        Native.GetAsyncKeyState(VK_ESCAPE);
        open = true;
        Draw();
        ticker.Start();
    }

    private void Track()
    {
        if (!open) return;
        if (Native.KeyDown(VK_ESCAPE)) { Finish(null); return; }
        var (x, y) = Native.LogicalPointer();
        double dx = x - center.X, dy = y - center.Y;
        int? sel = null;
        if (Math.Sqrt(dx * dx + dy * dy) >= vm.DeadZone && vm.Items.Length > 0)
        {
            // 항목은 오른쪽에서 시계 방향이다.
            var n = vm.Items.Length;
            var i = (int)Math.Round(Math.Atan2(dy, dx) / (2 * Math.PI) * n);
            i = (i % n + n) % n;
            if (vm.Items[i].Enabled) sel = i;
        }
        if (sel != selected)
        {
            selected = sel;
            Draw();
            Preview();
        }
        if (Native.KeyDown(VK_RETURN) || (held.Count > 0 && !Native.Modifiers().IsSupersetOf(held))) Finish(selected);
    }

    private void Resize(int delta)
    {
        wheel += delta;
        for (; Math.Abs(wheel) >= 120; wheel -= Math.Sign(wheel) * 120)
            bridge.Invoke(vm.SizeCommand, new Dictionary<string, object?> { ["generation"] = vm.Generation, ["delta"] = wheel < 0 ? 1 : -1 }, "hud");
    }

    private void Preview()
    {
        if (selected is { } i && i < vm.Items.Length && vm.Items[i].Preview is { } r) host.Show(r, Ui.ReducedMotion(vm.Motion));
        else host.Hide();
    }

    private void Finish(int? item)
    {
        if (!open) return;
        Close();
        var args = new Dictionary<string, object?> { ["generation"] = vm.Generation };
        if (item is { } i) args["item"] = i;
        bridge.Invoke(vm.ChooseCommand, args, "hud");
    }

    private void Close()
    {
        if (!open) return;
        open = false;
        ticker.Stop();
        surface.Hide();
        host.Hide();
    }

    private void Draw()
    {
        var radius = Tokens.Get("radial.radius");
        var at = Native.ToPhysical(center.X, center.Y, 1, 1);
        var scale = Native.Monitor(Native.MonitorFromPoint(new() { X = at.X, Y = at.Y }, 2)).Scale;
        float r = (float)(radius * scale), dead = (float)(vm.DeadZone * scale);
        using var img = LayeredWindow.Canvas((int)(r * 2), (int)(r * 2));
        using (var g = Graphics.FromImage(img))
        {
            g.SmoothingMode = SmoothingMode.AntiAlias;
            g.TextRenderingHint = System.Drawing.Text.TextRenderingHint.AntiAlias;
            var ink = Ui.Dark ? Color.White : Color.Black;
            using (var back = new SolidBrush(Ui.Dark ? Color.FromArgb(235, 32, 32, 32) : Color.FromArgb(235, 243, 243, 243))) g.FillEllipse(back, 0, 0, r * 2, r * 2);
            var n = Math.Max(vm.Items.Length, 1);
            var icon = (float)(Tokens.Get("radial.icon.size") * scale);
            var d = r - (float)((Tokens.Get("radial.item.size") / 2 + Tokens.Get("space.1")) * scale);
            for (var i = 0; i < vm.Items.Length; i++)
            {
                if (!vm.Items[i].Enabled) continue;
                float mid = 360f * i / n, half = 180f / n;
                if (i == selected)
                {
                    using var wedge = new GraphicsPath();
                    wedge.AddArc(0, 0, r * 2, r * 2, mid - half, half * 2);
                    if (dead > 0) wedge.AddArc(r - dead, r - dead, dead * 2, dead * 2, mid + half, -half * 2);
                    else wedge.AddLine(r, r, r, r);
                    wedge.CloseFigure();
                    using var fill = new SolidBrush(Paint.Of(Ui.Accent, Tokens.Get("overlay.fill_alpha")));
                    g.FillPath(fill, wedge);
                }
                var a = mid * MathF.PI / 180;
                TrayArt.DrawGlyph(g, vm.Items[i].Icon, ink, new RectangleF(r + MathF.Cos(a) * d - icon / 2, r + MathF.Sin(a) * d - icon / 2, icon, icon));
            }
            using var font = new Font("Segoe UI", (float)(Tokens.Get("type.caption.size") * scale), GraphicsUnit.Pixel);
            using var brush = new SolidBrush(ink);
            using var mode = new StringFormat { Alignment = StringAlignment.Center, LineAlignment = StringAlignment.Center };
            g.DrawString(selected is { } s && s < vm.Items.Length ? vm.Items[s].Title : vm.CancelLabel, font, brush, new RectangleF(r - r / 2, r - r / 4, r, r / 2), mode);
        }
        surface.Present(img, new Point(at.X - (int)r, at.Y - (int)r));
    }
}

// ───────────────────────────── 격자 편집기 ─────────────────────────────

/// 칸 단위로 영역을 그린다. 편집 중 상태이고 저장할 때 코어가 검증한다.
internal sealed class GridEditor(CoreBridge bridge)
{
    private record struct Cells(int C, int R, int W, int H);

    [Flags]
    private enum Edge { None = 0, Left = 1, Right = 2, Top = 4, Bottom = 8 }

    private PopupWindow? window;
    private readonly Canvas canvas = new();
    private readonly TextBox name = new();
    private Button? save, delete;
    private GridEditorVm vm = new();
    private readonly List<Cells> zones = [];
    private int columns, rows, gap, outer, selected;

    // 끌기 상태
    private bool pressed, creating;
    private Edge edge;
    private (int C, int R) start;
    private Windows.Foundation.Point origin;

    public void Apply(GridEditorVm next)
    {
        window?.Dismiss();
        if (!next.Visible) return;
        vm = next;
        (columns, rows, gap, outer, selected) = (vm.Columns, vm.Rows, vm.Gap, vm.GapOuter, -1);
        zones.Clear();
        zones.AddRange(vm.Zones.Where(z => z.Length == 4).Select(z => new Cells(z[0], z[1], z[2], z[3])));
        window ??= Create();
        name.Text = vm.Name;
        name.PlaceholderText = vm.Labels.Name;
        AutomationProperties.SetName(name, vm.Labels.Name);
        AutomationProperties.SetName(canvas, vm.Labels.Title);
        AutomationProperties.SetHelpText(canvas, vm.Labels.Hint);
        var root = new Grid { Background = Tokens.Brush("color.overlay.dim") };
        (canvas.Parent as Panel)?.Children.Remove(canvas);
        (name.Parent as Panel)?.Children.Remove(name);
        root.Children.Add(canvas);
        root.Children.Add(Toolbar());
        root.KeyDown += (_, e) =>
        {
            if (e.Key == VirtualKey.Escape) window!.Dismiss();
            else if (e.Key is VirtualKey.Delete or VirtualKey.Back && e.OriginalSource is not TextBox) Remove();
        };
        Ui.SetContent(window, root);
        var r = Native.ToPhysical(vm.Area);
        window.ShowAt(new(r.X, r.Y, r.Width, r.Height), activate: true);
        Draw();
    }

    private PopupWindow Create()
    {
        canvas.Background = Ui.Tint(0);
        canvas.SizeChanged += (_, _) => Draw();
        canvas.PointerPressed += Down;
        canvas.PointerMoved += Move;
        canvas.PointerReleased += (_, e) => { pressed = false; canvas.ReleasePointerCapture(e.Pointer); };
        canvas.PointerCaptureLost += (_, _) => pressed = false;
        name.Width = Tokens.Get("grid_editor.field.width");
        name.TextChanged += (_, _) => Refresh();
        return new PopupWindow(activates: true);
    }

    private FrameworkElement Toolbar()
    {
        var l = vm.Labels;
        delete = Ui.Button(l.Delete, Remove);
        save = Ui.Button(l.Save, Save);
        var row = Ui.Row(Tokens.Get("space.3"), name,
            Step(l.Columns, columns, 1, vm.MaxColumns, v => { columns = v; Clip(); }),
            Step(l.Rows, rows, 1, vm.MaxRows, v => { rows = v; Clip(); }),
            Step(l.Gap, gap, 0, vm.MaxGap, v => { gap = v; Draw(); }),
            Step(l.GapOuter, outer, 0, vm.MaxGap, v => { outer = v; Draw(); }),
            delete, Ui.Button(l.Cancel, () => window!.Dismiss()), save);
        var hint = Ui.Text(l.Hint, "caption", 0.65);
        var card = new Border
        {
            Child = Ui.Column(Tokens.Get("space.2"), row, hint), Padding = new Thickness(Tokens.Get("space.3")),
            CornerRadius = new CornerRadius(Tokens.Get("radius.large")), HorizontalAlignment = HorizontalAlignment.Center,
            VerticalAlignment = VerticalAlignment.Top, Margin = new Thickness(Tokens.Get("space.6")),
            Background = (Microsoft.UI.Xaml.Media.Brush)Application.Current.Resources["SolidBackgroundFillColorBaseBrush"],
        };
        return card;
    }

    private static StackPanel Step(string label, int value, int min, int max, Action<int> set)
    {
        var n = new NumberBox { Value = value, Minimum = min, Maximum = max, SpinButtonPlacementMode = NumberBoxSpinButtonPlacementMode.Compact };
        AutomationProperties.SetName(n, label);
        n.ValueChanged += (_, e) => { if (!double.IsNaN(e.NewValue)) set((int)e.NewValue); };
        return Ui.Row(Tokens.Get("space.1"), Ui.Text(label, wrap: false), n);
    }

    /// 격자가 줄면 밖으로 나간 부분을 자른다.
    private void Clip()
    {
        var kept = zones.Where(z => z.C < columns && z.R < rows)
            .Select(z => z with { W = Math.Min(z.W, columns - z.C), H = Math.Min(z.H, rows - z.R) }).ToList();
        zones.Clear();
        zones.AddRange(kept);
        if (selected >= zones.Count) selected = -1;
        Draw();
    }

    private Windows.Foundation.Rect Frame(Cells z)
    {
        double w = (canvas.ActualWidth - outer * 2 - gap * (columns - 1)) / columns, h = (canvas.ActualHeight - outer * 2 - gap * (rows - 1)) / rows;
        return new(outer + z.C * (w + gap), outer + z.R * (h + gap), Math.Max(w * z.W + gap * (z.W - 1), 0), Math.Max(h * z.H + gap * (z.H - 1), 0));
    }

    private (int C, int R) Cell(Windows.Foundation.Point p) =>
        (Math.Clamp((int)(p.X / Math.Max(canvas.ActualWidth, 1) * columns), 0, columns - 1),
         Math.Clamp((int)(p.Y / Math.Max(canvas.ActualHeight, 1) * rows), 0, rows - 1));

    private void Down(object s, PointerRoutedEventArgs e)
    {
        var p = e.GetCurrentPoint(canvas).Position;
        canvas.CapturePointer(e.Pointer);
        (pressed, creating, edge, start, origin) = (true, false, Edge.None, Cell(p), p);
        var h = Tokens.Get("grid_editor.handle");
        selected = -1;
        for (var i = zones.Count - 1; i >= 0; i--)
        {
            var f = Frame(zones[i]);
            if (p.X < f.Left - h || p.X > f.Right + h || p.Y < f.Top - h || p.Y > f.Bottom + h) continue;
            var on = (Math.Abs(p.X - f.Left) <= h ? Edge.Left : Math.Abs(p.X - f.Right) <= h ? Edge.Right : 0)
                | (Math.Abs(p.Y - f.Top) <= h ? Edge.Top : Math.Abs(p.Y - f.Bottom) <= h ? Edge.Bottom : 0);
            if (on == Edge.None && !f.Contains(p)) continue;
            (selected, edge) = (i, on);
            break;
        }
        Draw();
    }

    private void Move(object s, PointerRoutedEventArgs e)
    {
        if (!pressed) return;
        var p = e.GetCurrentPoint(canvas).Position;
        var (c, r) = Cell(p);
        if (edge != Edge.None)
        {
            if (selected < 0 || selected >= zones.Count) return;
            var z = zones[selected];
            int right = z.C + z.W, bottom = z.R + z.H;
            if (edge.HasFlag(Edge.Left)) { z.C = Math.Min(c, right - 1); z.W = right - z.C; }
            else if (edge.HasFlag(Edge.Right)) z.W = Math.Max(c - z.C + 1, 1);
            if (edge.HasFlag(Edge.Top)) { z.R = Math.Min(r, bottom - 1); z.H = bottom - z.R; }
            else if (edge.HasFlag(Edge.Bottom)) z.H = Math.Max(r - z.R + 1, 1);
            if (z == zones[selected]) return;
            zones[selected] = z;
        }
        else
        {
            // 누르기만 하면 고르기, 끌면 새 영역이다.
            if (!creating && Math.Abs(p.X - origin.X) + Math.Abs(p.Y - origin.Y) < Tokens.Get("space.1")) return;
            var z = new Cells(Math.Min(c, start.C), Math.Min(r, start.R), Math.Abs(c - start.C) + 1, Math.Abs(r - start.R) + 1);
            if (!creating)
            {
                creating = true;
                zones.Add(z);
                selected = zones.Count - 1;
            }
            else if (zones[selected] == z) return;
            else zones[selected] = z;
        }
        Draw();
    }

    private void Remove()
    {
        if (selected < 0 || selected >= zones.Count) return;
        zones.RemoveAt(selected);
        selected = -1;
        Draw();
    }

    private void Refresh()
    {
        if (delete is not null) delete.IsEnabled = selected >= 0;
        if (save is not null) save.IsEnabled = zones.Count > 0 && name.Text.Trim().Length > 0;
    }

    private void Draw()
    {
        Refresh();
        canvas.Children.Clear();
        if (canvas.ActualWidth <= 0) return;
        for (var c = 0; c < columns; c++)
            for (var r = 0; r < rows; r++)
                Box(Frame(new(c, r, 1, 1)), null, Ui.Tint(0.25), 1, 0, null);
        for (var i = 0; i < zones.Count; i++)
            Box(Frame(zones[i]), Tokens.Brush("color.overlay.zone"), i == selected ? Ui.AccentTint(1) : Ui.Tint(0.5),
                i == selected ? 3 : Tokens.Get("overlay.border"), Tokens.Get("overlay.radius"), $"{i + 1}");
    }

    private void Box(Windows.Foundation.Rect f, Microsoft.UI.Xaml.Media.Brush? fill, Microsoft.UI.Xaml.Media.Brush line, double width, double radius, string? label)
    {
        var b = new Border
        {
            Width = f.Width, Height = f.Height, Background = fill, BorderBrush = line, BorderThickness = new Thickness(width),
            CornerRadius = new CornerRadius(radius), IsHitTestVisible = false,
        };
        if (label is not null)
        {
            var t = Ui.Text(label, "input");
            t.HorizontalAlignment = HorizontalAlignment.Center;
            b.Child = t;
        }
        Canvas.SetLeft(b, f.X);
        Canvas.SetTop(b, f.Y);
        canvas.Children.Add(b);
    }

    private void Save()
    {
        var def = JsonSerializer.Serialize(new Dictionary<string, object?>
        {
            ["name"] = name.Text, ["columns"] = columns, ["rows"] = rows, ["zones"] = zones.Select(z => new[] { z.C, z.R, z.W, z.H }).ToArray(),
            ["gap"] = gap, ["gap_outer"] = outer,
        });
        window!.Dismiss();
        bridge.Invoke(vm.SaveCommand, new Dictionary<string, object?> { ["definition"] = def, ["display"] = vm.Display }, "hud");
    }
}
