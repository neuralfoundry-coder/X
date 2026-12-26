// 코어 화면이 함께 쓰는 창 하나: 온보딩, 가져오기, 백업, 번들, 저장 공간, 진단, 제거 (specs/11). 그리고 키보드 치트시트 (FR-CMD-026).
// 무엇을 보일지는 코어가 정한다. 여기서는 그리고 의도만 돌려준다.
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Automation;
using Microsoft.UI.Xaml.Automation.Peers;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Input;
using Windows.ApplicationModel.DataTransfer;
using Windows.System;

namespace XShell;

/// 시트와 안전 모드의 버튼 줄. Enter는 주 동작, Esc는 취소다.
internal static class DialogButtons
{
    public static FrameworkElement Make(DialogButtonVm[] buttons, Action<string> press)
    {
        StackPanel left = Ui.Row(Tokens.Get("space.2")), right = Ui.Row(Tokens.Get("space.2"));
        foreach (var b in buttons)
        {
            var v = Ui.Button(b.Label, () => press(b.Id), b.Style == "destructive", b.Enabled);
            if (b.Style == "primary") v.Style = (Style)Application.Current.Resources["AccentButtonStyle"];
            // 글자 칸이 먼저 처리한 Enter는 여기까지 오지 않는다.
            if (b.Style is "primary" or "cancel")
                v.KeyboardAccelerators.Add(new KeyboardAccelerator { Key = b.Style == "primary" ? VirtualKey.Enter : VirtualKey.Escape });
            v.KeyboardAcceleratorPlacementMode = KeyboardAcceleratorPlacementMode.Hidden;
            (b.Style == "primary" ? right : left).Children.Add(v);
        }
        return Ui.Split(left, right);
    }
}

public sealed class DialogView(CoreBridge bridge)
{
    private PlainWindow? window;
    private readonly Slot body = new();
    private DialogVm? vm;

    private void Press(string id, string button) => bridge.Settings(new() { ["view"] = "sheet_button", ["id"] = id, ["button"] = button });
    private void Set(string id, string key, string toml) =>
        bridge.Settings(new() { ["view"] = "sheet_value", ["id"] = id, ["key"] = key, ["toml_value"] = toml });

    public void Apply(DialogVm next)
    {
        if (!next.Visible)
        {
            // 그사이 다른 시트로 바뀌었으면 닫지 않는다.
            if (vm?.Id != next.Id) return;
            vm = null;
            window?.Conceal();
            return;
        }
        var moved = vm?.Id != next.Id || !Equals(vm?.Step?.FirstOrDefault(), next.Step?.FirstOrDefault());
        vm = next;
        window ??= Create();
        window.Title = next.Title;
        var width = Tokens.Get("dialog.width");
        var content = Content(next);
        // 다른 화면이면 예전 글자 칸을 기다리지 않는다.
        if (moved) body.Replace(content);
        else body.Set(content);
        window.Fit(content, width, Tokens.Get("dialog.max_height"));
        // 이미 떠 있으면 내용만 바꾼다. 값이 바뀔 때마다 앞으로 꺼내지 않는다.
        if (!window.Shown) window.Reveal();
        if (moved) Ui.Announce(body, next.Title);
    }

    private PlainWindow Create()
    {
        body.VerticalAlignment = VerticalAlignment.Stretch;
        body.VerticalContentAlignment = VerticalAlignment.Stretch;
        body.HorizontalContentAlignment = HorizontalAlignment.Stretch;
        body.DragOver += (_, e) =>
        {
            if (vm is { AcceptsDrop: true } && e.DataView.Contains(StandardDataFormats.StorageItems)) e.AcceptedOperation = DataPackageOperation.Copy;
        };
        body.Drop += Dropped;
        var w = new PlainWindow(Tokens.Get("dialog.width"), Tokens.Get("dialog.max_height"), () =>
        {
            if (vm is not { } v) return;
            vm = null;
            Press(v.Id, "close");
        });
        Ui.SetContent(w, body);
        return w;
    }

    private async void Dropped(object s, DragEventArgs e)
    {
        if (vm is not { AcceptsDrop: true } v || !e.DataView.Contains(StandardDataFormats.StorageItems)) return;
        var wait = e.GetDeferral();
        try
        {
            foreach (var i in await e.DataView.GetStorageItemsAsync())
                if (i.Path.Length > 0) Set(v.Id, "drop", Toml.String(i.Path));
        }
        finally { wait.Complete(); }
    }

    private ScrollViewer Content(DialogVm v)
    {
        double s2 = Tokens.Get("space.2"), s3 = Tokens.Get("space.3");
        body.AllowDrop = v.AcceptsDrop;
        var title = Ui.Text(v.Title, "title", bold: true);
        AutomationProperties.SetHeadingLevel(title, AutomationHeadingLevel.Level1);
        var col = Ui.Column(s3, Ui.Split(title, v.Step is { Length: 2 } n ? Ui.Text($"{n[0]} / {n[1]}", "caption", 0.65) : null));
        col.Padding = new Thickness(Tokens.Get("space.6"));
        if (v.Text.Length > 0) col.Children.Add(Ui.Text(v.Text));
        if (v.Error is { } e) col.Children.Add(Ui.Colored(e, "color.status.critical"));
        if (v.Code is { } c)
        {
            var text = Ui.Text(c, v.Prose ? "body" : "mono");
            text.IsTextSelectionEnabled = true;
            var card = Ui.Card(new ScrollViewer { Content = text, MaxHeight = Tokens.Get("dialog.max_height") / 2 });
            card.Padding = new Thickness(s2);
            col.Children.Add(card);
        }
        var act = new SettingRowActions((k, t) => Set(v.Id, k, t), (cmd, args) => bridge.Invoke(cmd, args, "settings"));
        foreach (var s in v.Sections) SettingRows.Section(col, s, [], act, null);
        col.Children.Add(DialogButtons.Make(v.Buttons, b => Press(v.Id, b)));
        return new ScrollViewer { Content = col };
    }
}

/// 지금 유효한 단축키를 화면 가운데에 띄운다. 포커스를 잃으면 닫는다.
public sealed class CheatsheetView : PopupWindow
{
    private readonly CoreBridge bridge;
    private readonly TextBlock title = Ui.Text("", "title", bold: true);
    private readonly TextBox search = new();
    private readonly ScrollViewer body = new();
    private CheatSheetVm vm = new();

    public CheatsheetView(CoreBridge bridge) : base(activates: true)
    {
        this.bridge = bridge;
        var root = new Grid { RowSpacing = Tokens.Get("space.3"), Padding = new Thickness(Tokens.Get("space.6")) };
        AutomationProperties.SetHeadingLevel(title, AutomationHeadingLevel.Level1);
        FrameworkElement[] rows = [title, search, body];
        for (var i = 0; i < rows.Length; i++)
        {
            root.RowDefinitions.Add(new() { Height = i == 2 ? new GridLength(1, GridUnitType.Star) : GridLength.Auto });
            Grid.SetRow(rows[i], i);
            root.Children.Add(rows[i]);
        }
        search.TextChanged += (_, _) => { if (Shown && search.Text != vm.Query) Send("cheatsheet_search", "text", search.Text); };
        root.PreviewKeyDown += (_, e) =>
        {
            if (e.Key != VirtualKey.Escape) return;
            e.Handled = true;
            Close_();
        };
        Activated += (_, e) => { if (e.WindowActivationState == WindowActivationState.Deactivated && Shown) Close_(); };
        Ui.SetContent(this, root);
    }

    private void Send(string view, string? key = null, string value = "")
    {
        var d = new Dictionary<string, object?> { ["view"] = view };
        if (key is not null) d[key] = value;
        bridge.Settings(d);
    }

    private void Close_() => Send("cheatsheet_close");

    public void Apply(CheatSheetVm next)
    {
        vm = next;
        if (!vm.Visible)
        {
            Dismiss();
            return;
        }
        title.Text = vm.Title;
        search.PlaceholderText = vm.Placeholder;
        AutomationProperties.SetName(search, vm.Placeholder);
        double width = Tokens.Get("cheatsheet.width"), height = Tokens.Get("cheatsheet.height");
        body.Content = vm.Empty is { } e ? Ui.Text(e, opacity: 0.65) : Groups(Math.Max((int)(width / Tokens.Get("cheatsheet.column.min")), 1));
        if (Shown) return;
        search.Text = vm.Query;
        var (work, _, scale) = Native.Monitor(Native.PointerMonitor());
        int w = Math.Min((int)(width * scale), work.Width), h = Math.Min((int)(height * scale), work.Height);
        ShowAt(new(work.X + (work.Width - w) / 2, work.Y + (work.Height - h) / 2, w, h), activate: true);
        search.Focus(FocusState.Programmatic);
    }

    /// 묶음을 차례대로 가장 짧은 단에 넣는다.
    private Grid Groups(int columns)
    {
        var grid = new Grid { ColumnSpacing = Tokens.Get("space.6") };
        var length = new int[columns];
        var stacks = new StackPanel[columns];
        for (var i = 0; i < columns; i++)
        {
            grid.ColumnDefinitions.Add(new() { Width = new GridLength(1, GridUnitType.Star) });
            Grid.SetColumn(stacks[i] = Ui.Column(Tokens.Get("space.4")), i);
            grid.Children.Add(stacks[i]);
        }
        foreach (var g in vm.Groups)
        {
            var at = Array.IndexOf(length, length.Min());
            length[at] += g.Rows.Length + 2;
            var head = Ui.Text(g.Title, bold: true);
            AutomationProperties.SetHeadingLevel(head, AutomationHeadingLevel.Level2);
            var col = Ui.Column(0, head);
            foreach (var r in g.Rows)
            {
                var b = Ui.Button("", () => Send("cheatsheet_run", "command", r.Command));
                b.Content = Ui.Split(Ui.Text(r.Title, wrap: false), Ui.Text(r.Keys, "mono", 0.65, wrap: false));
                (b.HorizontalAlignment, b.HorizontalContentAlignment) = (HorizontalAlignment.Stretch, HorizontalAlignment.Stretch);
                (b.Background, b.BorderThickness, b.Padding) = (Ui.Tint(0), new Thickness(0), new Thickness(Tokens.Get("space.1")));
                AutomationProperties.SetName(b, $"{r.Title}, {r.Keys}");
                col.Children.Add(b);
            }
            stacks[at].Children.Add(col);
        }
        return grid;
    }
}
