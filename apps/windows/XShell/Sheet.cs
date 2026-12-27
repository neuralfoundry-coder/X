// 모듈 공용 시트 (specs/05 §7.2, specs/06 §7). 뷰 모델이 준 순서대로 그리고 조작은 의도로 돌려보낸다.
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Automation;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Media;
using Microsoft.UI.Xaml.Shapes;
using Windows.Foundation;
using Windows.System;

namespace XShell;

/// 시트 하나. 검색 칸은 다시 그려도 남겨 입력과 한글 조합을 끊지 않는다.
public sealed class SheetUi : UserControl
{
    private readonly CoreBridge bridge;
    private readonly bool embedded;
    private readonly Func<Window> window;
    private readonly Border head = new();
    private readonly Slot body = new();
    private readonly TextBox search = new() { Visibility = Visibility.Collapsed };
    private bool filled;

    public SheetVm Vm { get; private set; } = new();

    public SheetUi(CoreBridge bridge, bool embedded, Func<Window> window)
    {
        (this.bridge, this.embedded, this.window) = (bridge, embedded, window);
        var col = Ui.Column(Tokens.Get("space.3"), head, search, body);
        col.Padding = new Thickness(Tokens.Get("space.4"));
        Content = new ScrollViewer { Content = col };
        search.TextChanged += (_, _) =>
        {
            if (Vm.Search is { } s && filled && search.Text != s.Value) Act(s.Id, search.Text);
        };
        KeyDown += (_, e) =>
        {
            if (e.Key != VirtualKey.Escape) return;
            e.Handled = true;
            Act("close");
        };
    }

    private void Act(string id, string value = "") => bridge.Sheet(Vm, id, value);

    public void Apply(SheetVm vm)
    {
        Vm = vm;
        double s1 = Tokens.Get("space.1"), s2 = Tokens.Get("space.2"), s3 = Tokens.Get("space.3");
        var title = Ui.Row(s2, embedded ? Ui.IconButton("\uE72B", Strings.Back, () => Act("close")) : null,
            Icons.Element(vm.Icon, 18), Ui.Text(vm.Title, "title", bold: true));
        var value = Ui.Text(vm.Value, "title", bold: true);
        value.Foreground = Ui.LevelBrush(vm.Level);
        var top = Ui.Column(s3, Ui.Split(title, value), vm.Subtitle.Length > 0 ? Ui.Text(vm.Subtitle, "caption", 0.65) : null);
        // 묶음이 바뀔 때마다 줄을 바꾼다.
        string? group = null;
        StackPanel? row = null;
        foreach (var t in vm.Tabs)
        {
            if (row is null || t.Group != group) top.Children.Add(row = Ui.Row(s1));
            group = t.Group;
            var b = new Button
            {
                Content = t.Locked ? Ui.Row(2, Ui.Text(t.Label, "caption", wrap: false), new FontIcon { Glyph = "\uE72E", FontSize = 9 }) : Ui.Text(t.Label, "caption", wrap: false),
                Padding = new Thickness(s2, 2, s2, 2),
                Background = t.Selected ? Ui.AccentTint(0.3) : Ui.Tint(0.06),
            };
            AutomationProperties.SetName(b, t.Label);
            AutomationProperties.SetItemStatus(b, t.Selected ? "selected" : "");
            b.Click += (_, _) => Act(t.Id);
            row.Children.Add(b);
        }
        if (vm.Chart is { } c) top.Children.Add(Chart(c));
        head.Child = top;

        search.Visibility = vm.Search is null ? Visibility.Collapsed : Visibility.Visible;
        if (vm.Search is { } q)
        {
            search.PlaceholderText = q.Placeholder;
            AutomationProperties.SetName(search, q.Placeholder);
            if (!filled) search.Text = q.Value;
            filled = true;
        }

        var col = Ui.Column(s3);
        foreach (var sec in vm.Sections.Where(x => x.Rows.Length > 0))
        {
            var p = Ui.Column(s2);
            if (sec.Title.Length > 0)
            {
                var h = Ui.Text(sec.Title, "caption", 0.65, bold: true);
                AutomationProperties.SetHeadingLevel(h, Microsoft.UI.Xaml.Automation.Peers.AutomationHeadingLevel.Level2);
                p.Children.Add(h);
            }
            foreach (var r in sec.Rows) p.Children.Add(Row(r));
            col.Children.Add(p);
        }
        // 단추는 좁은 창에서 잘리지 않게 세로로 쌓는다.
        if (vm.Buttons.Length > 0)
        {
            var wide = vm.Buttons.Sum(b => b.Label.Length) <= 30;
            var bs = wide ? Ui.Row(s2) : Ui.Column(s1);
            foreach (var b in vm.Buttons) bs.Children.Add(Ui.Button(b.Label, () => Press(b), b.Destructive));
            col.Children.Add(bs);
        }
        if (vm.Note.Length > 0) col.Children.Add(Ui.Text(vm.Note, "caption", 0.65));
        body.Set(col);
    }

    private async void Press(SheetButtonVm b)
    {
        if (b.SaveAs is not { } name) { Act(b.Id); return; }
        var target = Vm;
        if (await Pick.Save(window(), name) is { } path) bridge.Sheet(target, b.Id, path);
    }

    private FrameworkElement Row(SheetRowVm r)
    {
        var name = Ui.Text(r.Title);
        name.MaxLines = 2;
        if (r.Value.Length == 0) name.Foreground = Ui.LevelBrush(r.Level);
        var left = Ui.Column(2, name, r.Subtitle.Length > 0 ? Ui.Text(r.Subtitle, "caption", 0.65) : null);
        FrameworkElement lead = left;
        if (r.Check is { } on)
        {
            var box = new CheckBox { IsChecked = on, MinWidth = 0, Padding = new Thickness(0), VerticalAlignment = VerticalAlignment.Center };
            AutomationProperties.SetName(box, r.Title);
            box.Click += (_, _) => Act(r.Id, box.IsChecked == true ? "true" : "false");
            var g = new Grid { ColumnSpacing = Tokens.Get("space.2") };
            g.ColumnDefinitions.Add(new() { Width = GridLength.Auto });
            g.ColumnDefinitions.Add(new() { Width = new GridLength(1, GridUnitType.Star) });
            Grid.SetColumn(left, 1);
            g.Children.Add(box);
            g.Children.Add(left);
            lead = g;
        }
        var right = Ui.Row(Tokens.Get("space.1"));
        if (r.Value.Length > 0)
        {
            var v = Ui.Text(r.Value);
            v.Foreground = Ui.LevelBrush(r.Level);
            v.TextAlignment = TextAlignment.Right;
            right.Children.Add(v);
        }
        if (r.Control is { } c) right.Children.Add(Control(r, c));
        var actions = r.Actions.Select(a => (a.Label, true, false, (Action)(() => Act(a.Id)))).ToArray();
        if (actions.Length > 0) right.Children.Add(Ui.Menu(new FontIcon { Glyph = "\uE712", FontSize = 12 }, r.Title, actions));
        var all = Ui.Column(2, Ui.Split(lead, right));
        if (r.Fraction is { } f)
        {
            var bar = new ProgressBar { Maximum = 1, Value = Math.Clamp(f, 0, 1) };
            if (r.Level != "normal") bar.Foreground = Ui.LevelBrush(r.Level);
            all.Children.Add(bar);
        }
        if (actions.Length > 0) all.ContextFlyout = Ui.Flyout(actions);
        return all;
    }

    private UIElement Control(SheetRowVm r, ControlVm c) => c.Kind switch
    {
        "toggle" => Ui.Toggle(c.On, r.Title, on => Act(r.Id, on ? "true" : "false")),
        "number" => Ui.Row(Tokens.Get("space.1"), Ui.Number(c, r.Title, v => Act(r.Id, v)), c.Unit.Length > 0 ? Ui.Text(c.Unit, opacity: 0.65) : null),
        "choice" => Ui.Choice(c.Text, c.Options.Select(o => (o[0], o.Length > 1 ? o[1] : o[0])), r.Title, v => Act(r.Id, v)),
        "button" => Ui.Button(c.Label, () => Act(r.Id, "true"), c.Destructive),
        "text" => Ui.Field(c.Text, r.Title, v => Act(r.Id, v)),
        _ => Ui.Text(c.Text, opacity: 0.65),
    };

    private static FrameworkElement Chart(ChartVm c)
    {
        double w = Tokens.Get("panel.width") - Tokens.Get("space.4") * 2;
        const double h = 96;
        var canvas = new Canvas { Width = w, Height = h };
        foreach (var y in new[] { 0, 0.5, 1 })
            canvas.Children.Add(new Line { X2 = w, Y1 = y * h, Y2 = y * h, Stroke = Ui.Tint(0.1), StrokeThickness = 1 });
        foreach (var s in c.Series)
        {
            var brush = Color(s);
            foreach (var seg in s.Segments)
            {
                var pts = seg.Where(p => p.Length == 2).Select(p => new Point(p[0] * w, (1 - p[1]) * h)).ToArray();
                if (pts.Length == 1)
                {
                    var dot = new Ellipse { Width = 2, Height = 2, Fill = brush };
                    Canvas.SetLeft(dot, pts[0].X - 1);
                    Canvas.SetTop(dot, pts[0].Y - 1);
                    canvas.Children.Add(dot);
                }
                else if (pts.Length > 1)
                {
                    var line = new Polyline { Stroke = brush, StrokeThickness = 1.5, StrokeLineJoin = PenLineJoin.Round };
                    foreach (var p in pts) line.Points.Add(p);
                    canvas.Children.Add(line);
                }
            }
        }
        canvas.Children.Add(Ui.Text(c.Top, "caption", 0.65));
        var low = Ui.Text(c.Bottom, "caption", 0.65);
        Canvas.SetTop(low, h - 16);
        canvas.Children.Add(low);
        var all = Ui.Column(Tokens.Get("space.1"), canvas, Ui.Split(Ui.Text(c.Start, "caption", 0.65), Ui.Text(c.End, "caption", 0.65)));
        if (c.Series.Length > 1)
        {
            var legend = Ui.Row(Tokens.Get("space.2"));
            foreach (var s in c.Series)
                legend.Children.Add(Ui.Row(Tokens.Get("space.1"), new Ellipse { Width = 6, Height = 6, Fill = Color(s) }, Ui.Text(s.Label, "caption", 0.65)));
            all.Children.Add(legend);
        }
        AutomationProperties.SetName(all, c.Summary);
        return all;
    }

    private static SolidColorBrush Color(ChartSeriesVm s)
    {
        var b = Tokens.Brush($"color.chart.{(s.Color is >= 1 and <= 4 ? s.Color : 1)}");
        b.Opacity = s.Faint ? 0.35 : 1;
        return b;
    }
}

/// 시트를 붙일 곳을 고른다: 열린 패널 안, 아니면 알림 영역 옆의 창.
public sealed class SheetHost(CoreBridge bridge, PanelView panel)
{
    private sealed record Entry(SheetUi Ui, PlainWindow? Window);

    private readonly Dictionary<string, Entry> open = [];

    public void Apply(SheetVm vm)
    {
        if (!vm.Visible)
        {
            if (panel.SheetId == vm.Id) panel.Show(null);
            if (open.Remove(vm.Id, out var gone)) gone.Window?.Discard();
            return;
        }
        if (vm.Anchor == "panel" && panel.Shown)
        {
            if (!open.TryGetValue(vm.Id, out var e) || e.Window is not null || panel.SheetId != vm.Id)
            {
                e?.Window?.Discard();
                open[vm.Id] = e = new(new SheetUi(bridge, embedded: true, () => panel), null);
                e.Ui.Apply(vm);
                panel.Show(e.Ui);
                return;
            }
            e.Ui.Apply(vm);
            panel.Render();
            return;
        }
        if (open.TryGetValue(vm.Id, out var had) && had.Window is { } w)
        {
            had.Ui.Apply(vm);
            w.Title = vm.Title;
            return;
        }
        Create(vm);
    }

    private void Create(SheetVm vm)
    {
        SheetUi? ui = null;
        PlainWindow? w = null;
        w = new PlainWindow(Tokens.Get("panel.width") * (vm.Wide ? 1.8 : 1) + 16, Tokens.Get("settings.height"), () =>
        {
            open.Remove(vm.Id);
            bridge.Sheet(ui!.Vm, "close");
            w!.Discard();
        }) { Title = vm.Title };
        ui = new SheetUi(bridge, embedded: false, () => w);
        ui.Apply(vm);
        Ui.SetContent(w, ui);
        open[vm.Id] = new(ui, w);
        w.Reveal();
    }
}
