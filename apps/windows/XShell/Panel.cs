// X 패널 (specs/10 §4.7, 06). 타일은 커맨드에 연결된다. 알림 영역 옆에 뜬다.
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Automation;
using Microsoft.UI.Xaml.Controls;
using Windows.System;

namespace XShell;

public sealed class PanelView : PopupWindow
{
    private const int Columns = 3;
    /// 포커스를 잃어 닫힌 때 (`Environment.TickCount64`).
    public static long ClosedAt { get; private set; }

    private readonly CoreBridge bridge;
    private readonly Dictionary<string, ActionsVm> menus = [];
    private PanelVm vm = new();
    private SheetUi? sheet;
    /// 다시 그려도 남겨 입력과 한글 조합을 끊지 않는다.
    private readonly TextBox search = new();
    private readonly ContentControl body = new() { IsTabStop = false, HorizontalContentAlignment = HorizontalAlignment.Stretch };
    private readonly ScrollViewer root;
    private readonly Button edit;
    private readonly Button gear;
    private bool editing;

    public PanelView(CoreBridge bridge) : base(activates: true)
    {
        this.bridge = bridge;
        search.TextChanged += (_, _) => { if (Shown && search.Text != vm.Query) Send("panel_search", ("text", search.Text)); };
        search.KeyDown += (_, e) =>
        {
            if (e.Key != VirtualKey.Enter || vm.Results.FirstOrDefault(x => x.DisabledReason is null) is not { } r) return;
            e.Handled = true;
            Send("panel_run", ("command", r.Id));
        };
        edit = Ui.IconButton("\uE70F", "", () => { editing = !editing; Render(); });
        gear = Ui.IconButton("\uE713", "", () => bridge.Invoke("settings.window.open", "{}", "panel"));
        var col = Ui.Column(Tokens.Get("space.3"), Ui.Split(search, Ui.Row(Tokens.Get("space.1"), edit, gear)), body);
        col.Padding = new Thickness(Tokens.Get("space.4"));
        root = new ScrollViewer { Content = col };
        root.KeyDown += (_, e) => { if (e.Key == VirtualKey.Escape) Hide(); };
        Activated += (_, e) =>
        {
            if (e.WindowActivationState != WindowActivationState.Deactivated || !Shown) return;
            ClosedAt = Environment.TickCount64;
            Hide();
        };
    }

    private void Hide()
    {
        Dismiss();
        sheet = null;
        editing = false;
        bridge.Panel(false);
    }

    private string L(string key) => vm.Labels.GetValueOrDefault(key, "");

    private void Send(string view, params (string Key, object? Value)[] args)
    {
        var d = new Dictionary<string, object?> { ["view"] = view };
        foreach (var (k, v) in args) d[k] = v;
        bridge.Settings(d);
    }

    public void Apply(ActionsVm m)
    {
        menus[m.Target] = m;
        if (Shown && m.OnTile && sheet is null) Render();
    }

    public void Apply(PanelVm next)
    {
        vm = next;
        if (!vm.Visible)
        {
            if (Shown) Hide();
            return;
        }
        // 다시 열면 검색란을 비운다.
        if (!Shown) search.Text = vm.Query;
        if (sheet is null || !Shown) Render(activate: !Shown);
    }

    public string? SheetId => sheet?.Vm.Id;

    /// 시트를 타일 자리에 펼친다. `null`이면 타일로 돌아간다.
    public void Show(SheetUi? s)
    {
        sheet = s;
        if (Shown) Render();
    }

    /// 내용의 높이가 달라졌을 때.
    public void Render(bool activate = false)
    {
        if (sheet is null) Fill();
        FrameworkElement content = sheet is null ? root : sheet;
        if (!ReferenceEquals(Content, content)) Ui.SetContent(this, content);
        var width = Tokens.Get("panel.width");
        var (work, _, scale) = Native.Monitor(Native.MonitorFromPoint(default, 1));
        var gap = (int)(Tokens.Get("space.3") * scale);
        int w = (int)(width * scale), h = Math.Min((int)(Measure(content, width) * scale) + 2, work.Height - gap * 2);
        // 붙일 아이콘이 없으면 화면 가운데에 연다 (FR-CMD-066).
        ShowAt(vm.AsWindow ? new Windows.Graphics.RectInt32(work.X + (work.Width - w) / 2, work.Y + (work.Height - h) / 2, w, h)
            : new Windows.Graphics.RectInt32(work.Right - w - gap, work.Bottom - h - gap, w, h), activate);
    }

    private void Fill()
    {
        search.PlaceholderText = vm.Placeholder;
        AutomationProperties.SetName(search, vm.Placeholder);
        var label = editing ? L("done") : L("edit_tiles");
        ((FontIcon)edit.Content).Glyph = editing ? "\uE73E" : "\uE70F";
        foreach (var (b, name) in new[] { (edit, label), (gear, L("settings")) })
        {
            AutomationProperties.SetName(b, name);
            ToolTipService.SetToolTip(b, name);
        }
        var col = Ui.Column(Tokens.Get("space.3"));
        if (vm.Query.Length > 0) Results(col);
        else Tiles(col);
        if (vm.Automation.Length > 0)
        {
            var b = Plain(Ui.Row(Tokens.Get("space.1"), Icons.Element("icon.context", 14), Ui.Text(vm.Automation, "caption", wrap: false)), vm.Automation,
                () => bridge.Invoke("settings.window.open", new() { ["path"] = "receipt" }, "panel"));
            col.Children.Add(b);
        }
        foreach (var r in vm.Recent) col.Children.Add(Ui.Text(r, "caption", 0.65));
        body.Content = col;
    }

    private static Button Plain(UIElement content, string name, Action click)
    {
        var b = Ui.Button("", click);
        (b.Content, b.Background, b.BorderThickness, b.Padding) = (content, Ui.Tint(0), new Thickness(0), new Thickness(Tokens.Get("space.1")));
        (b.HorizontalAlignment, b.HorizontalContentAlignment) = (HorizontalAlignment.Stretch, HorizontalAlignment.Stretch);
        AutomationProperties.SetName(b, name);
        return b;
    }

    /// 커맨드 검색 결과 (FR-CMD-063).
    private void Results(StackPanel to)
    {
        if (vm.Empty is { } none) to.Children.Add(Ui.Text(none, opacity: 0.65));
        foreach (var r in vm.Results)
        {
            var left = Ui.Row(Tokens.Get("space.2"), Icons.Element(r.Icon, 18), Ui.Column(0, Ui.Text(r.Title, wrap: false),
                r.DisabledReason is { } why ? Ui.Text(why, "caption", 0.65) : null));
            to.Children.Add(Plain(Ui.Split(left, Ui.Text(r.Shortcut, "mono", 0.65, wrap: false)), $"{r.Title}, {r.DisabledReason ?? r.Shortcut}",
                () => Send("panel_run", ("command", r.Id))));
        }
    }

    /// 1×1, 2×1, 2×2 타일을 왼쪽 위부터 빈칸에 채운다 (FR-CMD-061).
    private static List<(int Col, int Row, int Cols, int Rows)> Place(TileVm[] tiles)
    {
        var used = new HashSet<int>();
        var cells = new List<(int, int, int, int)>();
        foreach (var t in tiles)
        {
            int w = Math.Clamp(t.Cols, 1, Columns), h = Math.Max(t.Rows, 1);
            for (var at = 0; ; at++)
            {
                int c = at % Columns, r = at / Columns;
                if (c + w > Columns) continue;
                var need = Enumerable.Range(r, h).SelectMany(y => Enumerable.Range(c, w).Select(x => y * Columns + x)).ToList();
                if (need.Any(used.Contains)) continue;
                used.UnionWith(need);
                cells.Add((c, r, w, h));
                break;
            }
        }
        return cells;
    }

    private void Tiles(StackPanel col)
    {
        double gap = Tokens.Get("panel.tile.gap"), small = Tokens.Get("space.1");
        var grid = new Grid { ColumnSpacing = gap, RowSpacing = gap };
        for (var c = 0; c < Columns; c++) grid.ColumnDefinitions.Add(new() { Width = new GridLength(1, GridUnitType.Star) });
        // 방향키로 옮기고 Enter와 Space로 실행하는 것은 단추와 XY 포커스가 맡는다.
        grid.XYFocusKeyboardNavigation = Microsoft.UI.Xaml.Input.XYFocusKeyboardNavigationMode.Enabled;
        var cells = Place(vm.Tiles);
        for (var r = 0; r < cells.Select(c => c.Row + c.Rows).DefaultIfEmpty().Max(); r++) grid.RowDefinitions.Add(new() { Height = new GridLength(Tokens.Get("panel.tile.size")) });
        for (var i = 0; i < vm.Tiles.Length; i++)
        {
            var t = vm.Tiles[i];
            FrameworkElement e = Tile(t, small);
            // 알림 타일은 옮기거나 뺄 수 없다.
            if (editing && !Notice(i)) e = Editor(i, e, small);
            Grid.SetColumn(e, cells[i].Col);
            Grid.SetRow(e, cells[i].Row);
            Grid.SetColumnSpan(e, cells[i].Cols);
            Grid.SetRowSpan(e, cells[i].Rows);
            grid.Children.Add(e);
        }
        col.Children.Add(grid);
        if (editing && vm.Available.Length > 0)
            col.Children.Add(Ui.Menu(L("add_tile"), L("add_tile"),
                vm.Available.Where(a => a.Length > 0).Select(a => (a[^1], true, false, (Action)(() => Send("panel_tile_add", ("id", a[0])))))));
        foreach (var t in vm.Tiles)
        {
            if (!menus.TryGetValue(t.Id, out var m) || !m.OnTile) continue;
            var row = Ui.Row(small);
            foreach (var a in m.Items) row.Children.Add(Ui.Button(a.Label, () => bridge.Invoke(a.Command, a.ArgsJson, "panel")));
            col.Children.Add(Ui.Column(small, Ui.Text(t.Title, "caption", 0.65), new ScrollViewer
            {
                Content = row, HorizontalScrollMode = ScrollMode.Auto, HorizontalScrollBarVisibility = ScrollBarVisibility.Auto,
                VerticalScrollMode = ScrollMode.Disabled, VerticalScrollBarVisibility = ScrollBarVisibility.Disabled,
            }));
        }
    }

    private bool Notice(int i) => vm.Tiles[i].Id.StartsWith("notice.");

    private Button Tile(TileVm t, double small)
    {
        var label = Ui.Text(t.Title, "caption", wrap: false);
        label.HorizontalAlignment = HorizontalAlignment.Center;
        var sub = t.Subtitle.Length > 0 ? Ui.Text(t.Subtitle, "caption", 0.65) : null;
        if (sub is not null) (sub.MaxLines, sub.TextAlignment, sub.TextTrimming) = (2, TextAlignment.Center, TextTrimming.CharacterEllipsis);
        var b = new Button
        {
            Content = Ui.Column(small, Icons.Element(t.Icon, 22), label, sub),
            HorizontalAlignment = HorizontalAlignment.Stretch,
            VerticalAlignment = VerticalAlignment.Stretch,
            Padding = new Thickness(small),
            CornerRadius = new CornerRadius(Tokens.Get("radius.medium")),
            IsEnabled = t.State != "unavailable" && !editing,
            Background = t.State switch
            {
                "on" => Ui.AccentTint(0.25),
                "attention" => new Microsoft.UI.Xaml.Media.SolidColorBrush(Tokens.Color("color.status.warning")) { Opacity = 0.25 },
                _ => Ui.Tint(0.06),
            },
        };
        if (vm.FocusTile == t.Id) (b.BorderBrush, b.BorderThickness) = (Ui.AccentTint(1), new Thickness(2));
        AutomationProperties.SetName(b, $"{t.Title} {t.Subtitle}".Trim());
        if (t.Subtitle.Length > 0) ToolTipService.SetToolTip(b, t.Subtitle);
        b.Click += (_, _) => bridge.Invoke(t.Command, t.ArgsJson, "panel");
        if (t.Id == "archive" && !editing) ArchiveViews.Accept(b, bridge);
        return b;
    }

    /// 타일 구성 편집 (FR-CMD-062). 키보드로도 옮길 수 있게 단추로 둔다.
    private Grid Editor(int i, FrameworkElement tile, double small)
    {
        var t = vm.Tiles[i];
        Button Small(string glyph, string name, bool enabled, Action run)
        {
            var b = Ui.IconButton(glyph, name, run);
            (b.IsEnabled, b.Padding, b.MinWidth) = (enabled, new Thickness(small), 0);
            ((FontIcon)b.Content).FontSize = 10;
            return b;
        }
        var row = Ui.Row(0,
            Small("\uE76B", $"← {t.Title}", i > 0 && !Notice(i - 1), () => Send("panel_tile_move", ("id", t.Id), ("before", vm.Tiles[i - 1].Id))),
            Small("\uE76C", $"→ {t.Title}", i + 1 < vm.Tiles.Length,
                () => Send("panel_tile_move", ("id", t.Id), ("before", i + 2 < vm.Tiles.Length ? vm.Tiles[i + 2].Id : null))),
            Small("\uE74D", $"{L("remove_tile")}, {t.Title}", true, () => Send("panel_tile_remove", ("id", t.Id))));
        (row.HorizontalAlignment, row.VerticalAlignment) = (HorizontalAlignment.Right, VerticalAlignment.Top);
        var g = new Grid();
        g.Children.Add(tile);
        g.Children.Add(row);
        return g;
    }
}
