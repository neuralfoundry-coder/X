// 설정 창 (specs/11 §7, 06). 스키마에서 만든 뷰 모델을 그대로 그린다 (FR-SET-054). 안전 모드 화면도 여기 있다.
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Automation;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Automation.Peers;
using Microsoft.UI.Xaml.Shapes;

namespace XShell;

/// TOML 값 쓰기.
public static class Toml
{
    public static string String(string s)
    {
        var b = new System.Text.StringBuilder("\"");
        foreach (var c in s)
            b.Append(c switch
            {
                '"' => "\\\"",
                '\\' => "\\\\",
                < ' ' or '\x7f' => $"\\u{(int)c:X4}",
                _ => c.ToString(),
            });
        return b.Append('"').ToString();
    }

    public static string List(IEnumerable<string> items) => $"[{string.Join(", ", items.Select(String))}]";
}

public sealed class SettingsView(CoreBridge bridge)
{
    private PlainWindow? window;
    private readonly ListView nav = new() { SelectionMode = ListViewSelectionMode.Single };
    private readonly TextBox search = new();
    private readonly Slot page = new();
    private SettingsVm vm = new();
    private bool applying;
    /// 이미 보여 준 강조 행. 값이 바뀔 때마다 다시 스크롤하지 않는다.
    private string? revealed;

    private string L(string key) => vm.Labels.GetValueOrDefault(key, "");

    private void Send(string intent, params (string Key, object? Value)[] args)
    {
        var d = new Dictionary<string, object?> { ["intent"] = intent };
        foreach (var (k, v) in args) d[k] = v;
        bridge.Settings(d);
    }

    public void Apply(SettingsVm next)
    {
        vm = next;
        if (!vm.Visible)
        {
            window?.Conceal();
            return;
        }
        window ??= Create();
        applying = true;
        nav.Items.Clear();
        foreach (var n in vm.Nav)
        {
            var row = Ui.Split(Ui.Row(Tokens.Get("space.2"), Icons.Element(n.Icon, 18), Ui.Text(n.Title, wrap: false)),
                n.Badge.Length > 0 ? Ui.Text(n.Badge, "caption", 0.65) : null);
            var item = new ListViewItem
            {
                Content = row, Tag = n.Id, HorizontalContentAlignment = HorizontalAlignment.Stretch,
                Margin = new Thickness(0, n.GroupStart ? Tokens.Get("space.3") : 0, 0, 0),
            };
            AutomationProperties.SetName(item, n.Badge.Length > 0 ? $"{n.Title}, {n.Badge}" : n.Title);
            nav.Items.Add(item);
            if (n.Id == vm.Page.Id) nav.SelectedItem = item;
        }
        // 고른 것이 바뀌었다는 알림은 이 처리가 끝난 뒤에 올 수 있다.
        nav.DispatcherQueue.TryEnqueue(() => applying = false);
        search.PlaceholderText = L("search");
        AutomationProperties.SetName(search, L("search"));
        var mark = vm.Page.Highlight is { } h ? $"{vm.Page.Id}/{h}" : null;
        // 새로 강조할 행이 있으면 예전 스크롤 자리를 지키지 않는다.
        if (mark is not null && mark != revealed) page.Replace(Page(true));
        else page.Set(Page(false));
        revealed = mark;
        window.Title = vm.Labels.GetValueOrDefault("window", "X");
        // 값이 바뀔 때마다 새 뷰가 온다. 이미 열려 있으면 앞으로 꺼내지 않는다.
        if (!window.Shown) window.Reveal();
    }

    private PlainWindow Create()
    {
        nav.SelectionChanged += (_, _) =>
        {
            if (!applying && nav.SelectedItem is ListViewItem { Tag: string id } && id != vm.Page.Id) Send("navigate", ("page", id));
        };
        search.TextChanged += (_, _) => Send("search", ("text", search.Text));
        var side = new Grid { RowSpacing = Tokens.Get("space.2"), Padding = new Thickness(Tokens.Get("space.3")) };
        side.RowDefinitions.Add(new() { Height = GridLength.Auto });
        side.RowDefinitions.Add(new() { Height = new GridLength(1, GridUnitType.Star) });
        Grid.SetRow(nav, 1);
        side.Children.Add(search);
        side.Children.Add(nav);
        var g = new Grid();
        g.ColumnDefinitions.Add(new() { Width = new GridLength(Tokens.Get("settings.sidebar.width") + Tokens.Get("space.6")) });
        g.ColumnDefinitions.Add(new() { Width = new GridLength(1, GridUnitType.Star) });
        page.VerticalAlignment = VerticalAlignment.Stretch;
        page.VerticalContentAlignment = VerticalAlignment.Stretch;
        page.HorizontalContentAlignment = HorizontalAlignment.Stretch;
        Grid.SetColumn(page, 1);
        g.Children.Add(side);
        g.Children.Add(page);
        var w = new PlainWindow(Tokens.Get("settings.width"), Tokens.Get("settings.height"), () => Send("close"));
        Ui.SetContent(w, g);
        return w;
    }

    private ScrollViewer Page(bool reveal)
    {
        var p = vm.Page;
        double s1 = Tokens.Get("space.1"), s3 = Tokens.Get("space.3");
        var col = Ui.Column(s3);
        col.Padding = new Thickness(Tokens.Get("space.6"));
        if (vm.Search.Length > 0)
        {
            col.Children.Add(Ui.Text(L("search"), bold: true));
            foreach (var r in vm.SearchResults)
            {
                var b = Ui.Button("", () => Send("navigate", ("page", r.Id)));
                b.Content = Ui.Column(0, Ui.Text(r.Title), Ui.Text(r.Subtitle, "caption", 0.65));
                b.HorizontalAlignment = HorizontalAlignment.Stretch;
                b.HorizontalContentAlignment = HorizontalAlignment.Left;
                AutomationProperties.SetName(b, r.Title);
                col.Children.Add(b);
            }
        }
        if (p.ModuleEnabled is { } on)
            col.Children.Add(Ui.Card(Ui.Split(Ui.Column(s1, Ui.Text(p.Title, "title", bold: true), Ui.Text(p.Usage, "caption", 0.65),
                    p.Summary.Length > 0 ? Ui.Text(p.Summary, "caption") : null),
                Ui.Toggle(on, p.Title, v => Send("set_module_enabled", ("module", p.Id), ("enabled", v))))));
        else col.Children.Add(Ui.Text(p.Title, "title", bold: true));
        foreach (var e in p.Errors) col.Children.Add(Ui.Colored(e, "color.status.critical"));
        foreach (var a in p.Availability)
            col.Children.Add(Ui.Card(Ui.Split(Ui.Column(s1, Ui.Text(a.Status, bold: true), Ui.Text(a.Reason, "caption")),
                a is { RemedyLabel: { } l, RemedyCommand: { } c } ? Ui.Button(l, () => bridge.Invoke(c, a.RemedyArgs, "settings")) : null)));
        var act = new SettingRowActions(
            (k, v) => Send("set_value", ("key", k), ("toml_value", v)),
            (cmd, args) => bridge.Invoke(cmd, args, "settings"),
            k => Send("reset_key", ("key", k)),
            (k, v) => Send("set_local", ("key", k), ("local", v)),
            k => Send("reveal_key", ("key", k)));
        foreach (var s in p.Sections) SettingRows.Section(col, s, vm.Labels, act, p.Highlight, reveal);
        var reset = p.Id != "permissions" && (p.ModuleEnabled is not null || p.Sections.Length > 0);
        col.Children.Add(Ui.Row(Tokens.Get("space.2"), Ui.Button(L("reveal"), () => Send("reveal_config")),
            p.Link.Length > 0 ? Ui.Button(L("copy_link"), () => Ui.Copy(p.Link)) : null,
            reset ? Ui.Button(L("reset_section"), () => Send("reset_section", ("section", p.Id))) : null));
        return new ScrollViewer { Content = col };
    }
}

/// 행이 돌려주는 의도. 시트에는 되돌리기와 기기별 적용이 없다.
public sealed record SettingRowActions(Action<string, string> Set, Action<string, string> Run, Action<string>? Reset = null,
    Action<string, bool>? Local = null, Action<string>? Reveal = null);

/// 설정 창과 시트가 함께 쓰는 행.
public static class SettingRows
{
    public static void Section(StackPanel to, SettingSectionVm s, Dictionary<string, string> labels, SettingRowActions act, string? highlight, bool reveal = false)
    {
        if (s.Title.Length > 0)
        {
            var head = Ui.Text(s.Title, bold: true);
            AutomationProperties.SetHeadingLevel(head, AutomationHeadingLevel.Level2);
            to.Children.Add(head);
        }
        var rows = Ui.Column(Tokens.Get("space.3"));
        foreach (var r in s.Rows) rows.Children.Add(Row(r, labels, act, r.Key == highlight, reveal));
        to.Children.Add(Ui.Card(rows));
    }

    private static FrameworkElement Row(SettingRowVm r, Dictionary<string, string> labels, SettingRowActions act, bool highlighted, bool bring)
    {
        string L(string k) => labels.GetValueOrDefault(k, "");
        var name = Ui.Row(Tokens.Get("space.1"), Ui.Text(r.Label), r.Pro ? Ui.Text("Pro", "caption", 0.65, bold: true) : null);
        if (r.Modified)
        {
            var dot = new Ellipse { Width = 6, Height = 6, Fill = Ui.AccentTint(1) };
            AutomationProperties.SetName(dot, L("modified"));
            name.Children.Add(dot);
        }
        var source = r.ShowKey ? $"{r.Key} · {r.Source}" : r.Source;
        var note = source.Length > 0 ? Ui.Text(source, "caption", 0.5) : null;
        if (note is not null) note.IsTextSelectionEnabled = true;
        CheckBox? local = null;
        if (r.Local is { } on && act.Local is { } setLocal)
        {
            local = new CheckBox { Content = Ui.Text(L("local"), "caption"), IsChecked = on, MinHeight = 0 };
            local.Click += (_, _) => setLocal(r.Key, local.IsChecked == true);
        }
        var left = Ui.Column(2, name, r.Description.Length > 0 ? Ui.Text(r.Description, "caption", 0.65) : null, note,
            r.Base is { } b ? Ui.Text($"{L("base")}: {b}", "caption", 0.65) : null,
            r.DisabledReason is { } why ? Ui.Colored(why, "color.status.warning") : null,
            r.Error is { } error ? Ui.Colored(error, "color.status.critical") : null,
            r.Control.Conflict is { Length: > 0 } conflict ? Ui.Colored(conflict, "color.status.critical") : null, local);
        var control = Control(r, act);
        if (control is Microsoft.UI.Xaml.Controls.Control c) c.IsEnabled = r.DisabledReason is null && !r.Pro;
        if (r.Control.Kind == "shortcut" && L("shortcut_hint") is { Length: > 0 } hint) ToolTipService.SetToolTip(control, hint);
        var reset = L("reset");
        var right = Ui.Row(Tokens.Get("space.1"), control, r.Control.Unit.Length > 0 ? Ui.Text(r.Control.Unit, opacity: 0.65) : null,
            r.Modified && act.Reset is { } undo ? Ui.IconButton("\uE7A7", $"{r.Label}, {reset}", () => undo(r.Key)) : null);
        var row = Ui.Split(left, right);
        if (act.Reveal is { } reveal)
            row.ContextFlyout = Ui.Flyout([(L("copy_key"), true, false, () => Ui.Copy(r.Key)), (L("reveal"), true, false, () => reveal(r.Key))]);
        if (highlighted)
        {
            row.Background = Ui.AccentTint(0.18);
            if (bring) row.Loaded += (_, _) => row.StartBringIntoView(new BringIntoViewOptions { VerticalAlignmentRatio = 0.5 });
        }
        return row;
    }

    private static FrameworkElement Control(SettingRowVm r, SettingRowActions act)
    {
        void Set(string toml) => act.Set(r.Key, toml);
        var c = r.Control;
        return c.Kind switch
        {
            "toggle" => Ui.Toggle(c.On, r.Label, v => Set(v ? "true" : "false")),
            "number" => Ui.Number(c, r.Label, Set),
            "choice" => Ui.Choice(c.Text, c.Options.Select(o => (o[0], o.Length > 1 ? o[1] : o[0])), r.Label, v => Set(Toml.String(v))),
            "shortcut" or "text" => Ui.Field(c.Text, r.Label, v => Set(Toml.String(v))),
            "list" => Ui.Field(string.Join(", ", c.Values), r.Label,
                v => Set(Toml.List(v.Split(',').Select(x => x.Trim()).Where(x => x.Length > 0)))),
            "button" => Ui.Button(c.Label, () =>
            {
                if (c.Command is { } cmd) act.Run(cmd, c.ArgsJson);
                else Set("true");
            }, c.Destructive),
            _ => Ui.Text(c.Text, opacity: 0.65),
        };
    }
}

/// 안전 모드 화면 (06 안전 모드, FR-SET-103).
public sealed class SafeModeView(CoreBridge bridge)
{
    private PlainWindow? window;
    private readonly Slot body = new();

    public void Apply(SafeModeVm vm)
    {
        if (!vm.Visible)
        {
            window?.Conceal();
            return;
        }
        var col = Ui.Column(Tokens.Get("space.3"), Ui.Text(vm.Title, "title", bold: true), Ui.Text(vm.Reason));
        col.Padding = new Thickness(Tokens.Get("space.6"));
        if (vm.Note is { } note) col.Children.Add(Ui.Colored(note, "color.status.warning"));
        if (vm.Reverted.Length > 0) col.Children.Add(Ui.Text(vm.RevertedLabel, bold: true));
        foreach (var r in vm.Reverted) col.Children.Add(Ui.Text($"• {r}", "caption"));
        foreach (var m in vm.Modules)
            col.Children.Add(Ui.Split(Ui.Row(Tokens.Get("space.2"), Ui.Text(m.Title), m.Suspect ? Ui.Colored(vm.SuspectLabel, "color.status.warning") : null),
                Ui.Toggle(m.Enabled, m.Title, on => bridge.Settings(new() { ["intent"] = "set_module_enabled", ["module"] = m.Id, ["enabled"] = on }))));
        col.Children.Add(DialogButtons.Make(vm.Buttons, b => bridge.Settings(new() { ["view"] = "sheet_button", ["id"] = "safe-mode", ["button"] = b })));
        body.Set(new ScrollViewer { Content = col });
        if (window is null)
        {
            window = new PlainWindow(Tokens.Get("prompt.width"), Tokens.Get("settings.height"), () => { }) { Title = "X" };
            Ui.SetContent(window, body);
        }
        if (!window.Shown) window.Reveal();
    }
}
