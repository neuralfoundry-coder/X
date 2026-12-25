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

    public PanelView(CoreBridge bridge) : base(activates: true)
    {
        this.bridge = bridge;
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
        bridge.Panel(false);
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
        var body = sheet as FrameworkElement ?? Tiles();
        if (!ReferenceEquals(Content, body)) Ui.SetContent(this, body);
        var width = Tokens.Get("panel.width");
        var (work, _, scale) = Native.Monitor(Native.MonitorFromPoint(default, 1));
        var gap = (int)(Tokens.Get("space.3") * scale);
        int w = (int)(width * scale), h = Math.Min((int)(Measure(body, width) * scale) + 2, work.Height - gap * 2);
        ShowAt(new(work.Right - w - gap, work.Bottom - h - gap, w, h), activate);
    }

    private FrameworkElement Tiles()
    {
        double gap = Tokens.Get("panel.tile.gap"), small = Tokens.Get("space.1");
        var grid = new Grid { ColumnSpacing = gap, RowSpacing = gap };
        for (var c = 0; c < Columns; c++) grid.ColumnDefinitions.Add(new() { Width = new GridLength(1, GridUnitType.Star) });
        // 방향키로 옮기고 Enter와 Space로 실행하는 것은 단추와 XY 포커스가 맡는다.
        grid.XYFocusKeyboardNavigation = Microsoft.UI.Xaml.Input.XYFocusKeyboardNavigationMode.Enabled;
        for (var i = 0; i < vm.Tiles.Length; i++)
        {
            var t = vm.Tiles[i];
            if (i % Columns == 0) grid.RowDefinitions.Add(new() { Height = GridLength.Auto });
            var label = Ui.Text(t.Title, "caption", wrap: false);
            label.HorizontalAlignment = HorizontalAlignment.Center;
            var sub = t.Subtitle.Length > 0 ? Ui.Text(t.Subtitle, "caption", 0.65) : null;
            if (sub is not null) (sub.MaxLines, sub.TextAlignment, sub.TextTrimming) = (2, TextAlignment.Center, TextTrimming.CharacterEllipsis);
            var b = new Button
            {
                Content = Ui.Column(small, Icons.Element(t.Icon, 22), label, sub),
                MinHeight = Tokens.Get("panel.tile.size"),
                HorizontalAlignment = HorizontalAlignment.Stretch,
                VerticalAlignment = VerticalAlignment.Stretch,
                Padding = new Thickness(small),
                CornerRadius = new CornerRadius(Tokens.Get("radius.medium")),
                IsEnabled = t.State != "unavailable",
                Background = t.State switch
                {
                    "on" => Ui.AccentTint(0.25),
                    "attention" => new Microsoft.UI.Xaml.Media.SolidColorBrush(Tokens.Color("color.status.warning")) { Opacity = 0.25 },
                    _ => Ui.Tint(0.06),
                },
            };
            AutomationProperties.SetName(b, $"{t.Title} {t.Subtitle}".Trim());
            if (t.Subtitle.Length > 0) ToolTipService.SetToolTip(b, t.Subtitle);
            b.Click += (_, _) => bridge.Invoke(t.Command, t.ArgsJson, "panel");
            Grid.SetColumn(b, i % Columns);
            Grid.SetRow(b, i / Columns);
            grid.Children.Add(b);
        }
        var title = Ui.Text("X", "title", bold: true);
        var col = Ui.Column(Tokens.Get("space.3"),
            Ui.Split(title, Ui.IconButton("\uE713", Strings.Settings, () => bridge.Invoke("settings.window.open", "{}", "panel"))), grid);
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
        foreach (var r in vm.Recent) col.Children.Add(Ui.Text(r, "caption", 0.65));
        col.Padding = new Thickness(Tokens.Get("space.4"));
        var root = new ScrollViewer { Content = col };
        root.KeyDown += (_, e) => { if (e.Key == VirtualKey.Escape) Hide(); };
        return root;
    }
}
