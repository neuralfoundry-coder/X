// 알림 영역 모듈의 화면: 보조 바, 항목 검색, 구역 편집기, 동의 (specs/03 §7).
// 무엇을 보일지는 모두 코어가 정한다. 여기서는 그리고, 사용자의 동작을 그대로 돌려보낸다.
// 꾸미기 레이어(`menubar.appearance`)는 Windows에서 지원하지 않아(FR-MNB-060–063) 받아도 그리지 않는다.
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Automation;
using Microsoft.UI.Xaml.Controls;
using Windows.ApplicationModel.DataTransfer;
using Windows.System;

namespace XShell;

public sealed class MenubarViews(CoreBridge bridge)
{
    private SecondaryBar? bar;
    private ItemSearch? search;
    private SectionEditor? editor;
    private bool asking;

    private Action<Dictionary<string, object?>> Sender(string surface) => payload =>
        bridge.Settings(new() { ["intent"] = "module", ["module"] = "menubar", ["surface"] = surface, ["payload"] = payload });

    private void Run(string id) => bridge.Invoke(id, "{}", "settings");

    public void Route(string kind, string json)
    {
        switch (kind)
        {
            case "menubar.bar": (bar ??= new(Sender(kind))).Apply(Vm.Parse<SecondaryBarVm>(json)); break;
            case "menubar.search": (search ??= new(Sender(kind))).Apply(Vm.Parse<ItemSearchVm>(json)); break;
            case "menubar.editor": (editor ??= new(Sender(kind), Run)).Apply(Vm.Parse<EditorVm>(json)); break;
            case "menubar.consent": Consent(Vm.Parse<ConsentVm>(json), Sender(kind)); break;
        }
    }

    /// 동의 (FR-MNB-013, 084). 기본 단추가 없어 무심코 Enter를 눌러 켜지지 않는다.
    private void Consent(ConsentVm vm, Action<Dictionary<string, object?>> send)
    {
        if (!vm.Visible || asking) return;
        asking = true;
        Ask.Show(vm.Title, vm.Body, [(vm.Accept, "", false), (vm.Decline, "", false), (vm.OsSettings, "", false)], (i, _) =>
        {
            asking = false;
            send(new() { ["action"] = "consent", ["kind"] = vm.Kind, ["accept"] = i == 0 });
            if (i == 2) Run("menubar.system.open-settings");
        });
    }

    /// 항목 그림. 빈 식별자는 X 자신의 아이콘이다.
    internal static FrameworkElement Picture(string appId, byte[]? png)
    {
        if (appId.Length > 0 && png is { Length: > 0 })
        {
            var i = new Image { Width = 18, Height = 18 };
            Load(i, png);
            return i;
        }
        // 식별자가 실행 파일 경로면 그 아이콘을 쓴다.
        return Icons.Element(appId.Length == 0 ? "icon.x" : Path.IsPathFullyQualified(appId) ? $"app:{appId}" : "icon.app", 18);
    }

    private static async void Load(Image i, byte[] png) => i.Source = await Ui.Png(png);
}

/// 보조 바 (FR-MNB-040–044). 앞 앱의 포커스와 키 입력을 건드리지 않는다.
internal sealed class SecondaryBar : PopupWindow
{
    private readonly Action<Dictionary<string, object?>> send;
    private readonly Ticker watch;
    private bool inside, armed;

    public SecondaryBar(Action<Dictionary<string, object?>> send) : base(activates: false)
    {
        this.send = send;
        watch = new(Watch);
    }

    public void Apply(SecondaryBarVm vm)
    {
        if (!vm.Visible)
        {
            watch.Stop();
            Dismiss();
            return;
        }
        var row = Ui.Row(0);
        row.Padding = new Thickness(Tokens.Get("space.2"), Tokens.Get("space.1"), Tokens.Get("space.2"), Tokens.Get("space.1"));
        row.Background = Ui.Tint(0);
        foreach (var i in vm.Items) row.Children.Add(Item(i));
        if (vm.Items.Length == 0) row.Children.Add(Ui.Text(vm.Empty, "caption", 0.65));
        row.PointerEntered += (_, _) => { inside = true; send(new() { ["action"] = "hover", ["on"] = true }); };
        row.PointerExited += (_, _) => { inside = false; send(new() { ["action"] = "hover", ["on"] = false }); };
        Ui.SetContent(this, row);
        row.Measure(new(double.PositiveInfinity, double.PositiveInfinity));
        var a = Native.ToPhysical(vm.Anchor.X, vm.Anchor.Y, vm.Anchor.W, vm.Anchor.H);
        var (work, full, scale) = Native.Monitor(Native.MonitorFromPoint(new() { X = a.X + a.Width / 2, Y = a.Y + a.Height / 2 }, 2));
        var gap = (int)(Tokens.Get("space.2") * scale);
        int w = Math.Min((int)(row.DesiredSize.Width * scale), work.Width - gap * 2), h = (int)(row.DesiredSize.Height * scale);
        // 작업 표시줄이 아래에 있으면 그 위에, 위에 있으면 그 아래에 둔다.
        var y = a.Y + a.Height / 2 > full.Y + full.Height / 2 ? work.Bottom - h - gap : work.Y + gap;
        ShowAt(new(Math.Clamp(a.Right - w, work.X + gap, Math.Max(work.Right - w - gap, work.X + gap)), y, w, h), activate: false);
        armed = false;
        watch.Start();
    }

    private Button Item(BarItemVm vm)
    {
        // 항목 그림이 없으면 앱 아이콘만으로는 같은 앱의 항목을 구분할 수 없어 제목을 함께 쓴다.
        var b = new Button
        {
            Content = Ui.Row(Tokens.Get("space.2"), MenubarViews.Picture(vm.AppId, vm.ImagePng), vm.ImagePng is null ? Ui.Text(vm.Title, "caption", wrap: false) : null),
            Background = Ui.Tint(0), BorderThickness = new Thickness(0), Padding = new Thickness(Tokens.Get("space.2"), 4, Tokens.Get("space.2"), 4),
        };
        var name = vm.Title == vm.AppName ? vm.Title : $"{vm.Title} — {vm.AppName}";
        AutomationProperties.SetName(b, name);
        ToolTipService.SetToolTip(b, name);
        void Click(string button) => send(new() { ["action"] = "activate", ["id"] = vm.Id, ["button"] = button });
        b.Click += (_, _) => Click(Native.Modifiers().Contains("alt") ? "alt-left" : "left");
        b.RightTapped += (_, _) => Click("right");
        return b;
    }

    /// 바깥 클릭과 Esc. 떠 있는 동안만 상태를 읽고, 이벤트를 막지 않는다.
    private void Watch()
    {
        // VK_LBUTTON, VK_RBUTTON, VK_ESCAPE
        var down = Native.KeyDown(1) || Native.KeyDown(2);
        // 바를 연 클릭이 끝나기를 기다린다.
        if (!armed) { armed = !down; return; }
        if ((!down || inside) && !Native.KeyDown(0x1B)) return;
        watch.Stop();
        send(new() { ["action"] = "close" });
    }
}

/// 항목 검색 (FR-MNB-050).
internal sealed class ItemSearch : PopupWindow
{
    private readonly Action<Dictionary<string, object?>> send;
    private readonly TextBox field = new() { FontSize = Tokens.Get("type.input.size"), BorderThickness = new Thickness(0), Background = Ui.Tint(0) };
    private readonly StackPanel list = new();
    private readonly TextBlock message = Ui.Text("", "caption", 0.65), hint = Ui.Text("", "caption", 0.65);
    private nint monitor, previous;

    public ItemSearch(Action<Dictionary<string, object?>> send) : base(activates: true)
    {
        this.send = send;
        var col = Ui.Column(Tokens.Get("space.2"), field, list, message, hint);
        col.Padding = new Thickness(Tokens.Get("space.4"));
        Ui.SetContent(this, col);
        field.TextChanged += (_, _) => { if (Shown) send(new() { ["action"] = "query", ["text"] = field.Text }); };
        field.PreviewKeyDown += (_, e) =>
        {
            var mods = Native.Modifiers();
            Dictionary<string, object?>? act = e.Key switch
            {
                VirtualKey.Down => new() { ["action"] = "move", ["delta"] = 1 },
                VirtualKey.Up => new() { ["action"] = "move", ["delta"] = -1 },
                VirtualKey.Escape => new() { ["action"] = "close" },
                VirtualKey.Enter => new() { ["action"] = "submit", ["button"] = mods.Contains("alt") ? "alt-left" : mods.Contains("ctrl") ? "right" : "left" },
                _ => null,
            };
            if (act is null) return;
            e.Handled = true;
            send(act);
        };
        Activated += (_, e) =>
        {
            if (e.WindowActivationState == WindowActivationState.Deactivated && Shown) send(new() { ["action"] = "close" });
        };
    }

    public void Apply(ItemSearchVm vm)
    {
        if (!vm.Visible)
        {
            var mine = Shown && Native.GetForegroundWindow() == Hwnd;
            Dismiss();
            if (mine && Native.IsWindow(previous)) Native.SetForegroundWindow(previous);
            return;
        }
        var first = !Shown;
        // 조합 중인 글자를 덮어쓰지 않는다.
        if (first) field.Text = vm.Query;
        field.PlaceholderText = vm.Placeholder;
        AutomationProperties.SetName(field, vm.Placeholder);
        list.Children.Clear();
        for (var i = 0; i < vm.Rows.Length; i++)
        {
            var id = vm.Rows[i].Id;
            list.Children.Add(PaletteRow.Make(vm.Rows[i], i == vm.Selected, () => send(new() { ["action"] = "activate", ["id"] = id, ["button"] = "left" })));
        }
        (message.Text, hint.Text) = (vm.Message, vm.Hint);
        message.Visibility = vm.Message.Length > 0 ? Visibility.Visible : Visibility.Collapsed;
        if (first)
        {
            previous = Native.GetForegroundWindow();
            monitor = Native.PointerMonitor();
        }
        var (work, _, scale) = Native.Monitor(monitor);
        var width = Tokens.Get("palette.width");
        int w = (int)(width * scale), h = Math.Min((int)(Measure((FrameworkElement)Content, width) * scale), (int)(work.Height * 0.75));
        ShowAt(new(work.X + (work.Width - w) / 2, work.Y + work.Height / 5, w, h), first);
        if (first) field.Focus(FocusState.Programmatic);
    }
}

/// 구역 편집기 (FR-MNB-023, 026, 054, 056).
internal sealed class SectionEditor(Action<Dictionary<string, object?>> send, Action<string> run)
{
    private PlainWindow? window;
    private readonly Slot body = new();
    private EditorVm vm = new();
    /// 단축키를 입력하는 중인 항목.
    private string? binding;

    public void Apply(EditorVm next)
    {
        vm = next;
        if (!vm.Visible)
        {
            window?.Conceal();
            return;
        }
        if (window is null)
        {
            window = new PlainWindow(Tokens.Get("settings.width"), Tokens.Get("settings.height"), () => send(new() { ["action"] = "close" }));
            body.HorizontalContentAlignment = HorizontalAlignment.Stretch;
            Ui.SetContent(window, body);
        }
        window.Title = vm.Title;
        body.Set(Build());
        // 항목이 바뀔 때마다 새 뷰가 온다. 이미 열려 있으면 앞으로 꺼내지 않는다.
        if (!window.Shown) window.Reveal();
    }

    private void Place(string id, string section, int index) =>
        send(new() { ["action"] = "place", ["id"] = id, ["section"] = section, ["index"] = index });

    private ScrollViewer Build()
    {
        var col = Ui.Column(Tokens.Get("space.3"), Ui.Split(
            Ui.Column(2, Ui.Text(vm.State, "title", bold: true), vm.Detail.Length > 0 ? Ui.Text(vm.Detail, opacity: 0.65) : null),
            vm.Action is { Length: 2 } a ? Ui.Button(a[0], () => run(a[1])) : null),
            vm.Note.Length > 0 ? Ui.Text(vm.Note, opacity: 0.65) : null);
        col.Padding = new Thickness(Tokens.Get("space.6"));
        foreach (var z in vm.Zones)
        {
            var rows = Ui.Column(0);
            if (z.Items.Length == 0) rows.Children.Add(Ui.Text(z.Empty, "caption", 0.65));
            for (var i = 0; i < z.Items.Length; i++) rows.Children.Add(Item(z, i, z.Items[i]));
            var card = Ui.Card(rows);
            Accept(card, z.Id, z.Items.Length);
            col.Children.Add(Ui.Column(Tokens.Get("space.1"), Ui.Text(z.Title, bold: true), card));
        }
        return new ScrollViewer { Content = col };
    }

    private void Accept(UIElement e, string zone, int index)
    {
        if (!vm.Editable) return;
        e.AllowDrop = true;
        e.DragOver += (_, d) =>
        {
            if (d.DataView.Contains(StandardDataFormats.Text)) d.AcceptedOperation = DataPackageOperation.Move;
        };
        e.Drop += async (_, d) =>
        {
            d.Handled = true;
            if (d.DataView.Contains(StandardDataFormats.Text)) Place(await d.DataView.GetTextAsync(), zone, index);
        };
    }

    private Border Item(EditorZoneVm z, int index, EditorItemVm i)
    {
        var movable = vm.Editable && !i.Locked;
        var left = Ui.Row(Tokens.Get("space.3"), MenubarViews.Picture(i.AppId, i.ImagePng),
            Ui.Column(0, Ui.Text(i.Title, wrap: false), i.AppName != i.Title ? Ui.Text(i.AppName, "caption", 0.65) : null),
            i.Note.Length > 0 ? Ui.Text(i.Note, "caption", 0.65) : null);
        FrameworkElement right;
        if (i.Locked)
        {
            right = new FontIcon { Glyph = "\uE72E", FontSize = 12 };
            AutomationProperties.SetName(right, i.Note);
        }
        else if (binding == i.Id)
            right = Ui.Field("", vm.ShortcutLabel, chord =>
            {
                binding = null;
                send(new() { ["action"] = "shortcut", ["id"] = i.Id, ["chord"] = chord });
            }, "Ctrl+Alt+V");
        else right = Ui.Button(vm.ShortcutLabel, () => { binding = i.Id; body.Set(Build()); });
        var row = new Border
        {
            Child = Ui.Split(left, right), Padding = new Thickness(0, Tokens.Get("space.1"), 0, Tokens.Get("space.1")),
            Background = Ui.Tint(0), CanDrag = movable,
        };
        if (movable)
        {
            row.DragStarting += (_, e) => e.Data.SetText(i.Id);
            // 끌기를 쓰지 못하는 사용자를 위한 같은 동작.
            row.ContextFlyout = Ui.Flyout(vm.Zones.Where(o => o.Id != z.Id).Select(o => (o.Title, true, false, (Action)(() => Place(i.Id, o.Id, o.Items.Length)))));
        }
        Accept(row, z.Id, index);
        return row;
    }
}
