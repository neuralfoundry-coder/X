// 캡처의 보통 창: 권한 안내 (FR-CAP-094), QR 결과 (FR-CAP-067), 기록 (FR-CAP-075–080).
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Automation;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Media;
using Microsoft.UI.Xaml.Media.Imaging;
using Windows.System;

namespace XShell;

internal sealed class CaptureWindows(CoreBridge bridge)
{
    private PlainWindow? ask, qr, list;

    // ── 권한, QR ──

    public void Permission(PermissionVm vm)
    {
        ask?.Discard();
        ask = vm.Visible ? Message(vm.Title, vm.Body, false, vm.Buttons, id => bridge.Capture("permission", new() { ["id"] = id }), "cancel") : null;
    }

    public void Code(CodeVm vm)
    {
        qr?.Discard();
        qr = vm.Visible ? Message("", vm.Text, true, vm.Buttons, id => bridge.Capture("code", new() { ["id"] = id }), "close") : null;
    }

    private static PlainWindow Message(string title, string text, bool mono, ButtonVm[] buttons, Action<string> act, string dismiss)
    {
        var width = Tokens.Get("capture.dialog.width");
        var body = Ui.Text(text, mono ? "mono" : "body");
        body.IsTextSelectionEnabled = true;
        var row = Ui.Row(Tokens.Get("space.2"), [.. buttons.Select(b => CaptureUi.Button(b, act, iconOnly: false))]);
        row.HorizontalAlignment = HorizontalAlignment.Right;
        var col = Ui.Column(Tokens.Get("space.3"), title.Length > 0 ? Ui.Text(title, "title", bold: true) : null, body, row);
        col.Padding = new Thickness(Tokens.Get("space.6"));
        col.KeyDown += (_, e) => { if (e.Key == VirtualKey.Escape) act(dismiss); };
        var w = new PlainWindow(width, width / 2, () => act(dismiss)) { Title = title.Length > 0 ? title : "X" };
        Ui.SetContent(w, new ScrollViewer { Content = col });
        w.Fit(col, width, Tokens.Get("dialog.max_height"));
        w.Reveal();
        return w;
    }

    // ── 기록 ──

    private readonly TextBox query = new();
    private readonly Slot filters = new();
    private readonly TextBlock message = Ui.Text("", opacity: 0.65);
    private readonly GridView grid = new() { SelectionMode = ListViewSelectionMode.Single, IsItemClickEnabled = false };
    private Dictionary<ulong, WriteableBitmap> images = [];
    private HistoryVm vm = new();
    private int asked = -1;

    private void History(string action, string value) => bridge.Capture("history", new() { ["action"] = action, ["value"] = value });
    private void Item(long id, string action) => bridge.Capture("history", new() { ["id"] = id, ["action"] = action });

    public void History(HistoryVm next)
    {
        vm = next;
        if (!vm.Visible)
        {
            list?.Conceal();
            images = [];
            grid.Items.Clear();
            asked = -1;
            return;
        }
        var first = list is not { Shown: true };
        list ??= Create();
        list.Title = vm.Title;
        query.PlaceholderText = vm.Placeholder;
        AutomationProperties.SetName(query, vm.Placeholder);
        if (first) query.Text = vm.Query;
        filters.Set(Ui.Row(Tokens.Get("space.2"), Filter("app", vm.Apps, vm.App), Filter("mode", vm.Modes, vm.Mode), Filter("date", vm.Dates, vm.Date)));
        message.Text = vm.Message ?? "";
        message.Visibility = vm.Message is null ? Visibility.Collapsed : Visibility.Visible;
        // 이미 옮긴 그림은 다시 옮기지 않는다.
        var kept = new Dictionary<ulong, WriteableBitmap>();
        foreach (var r in vm.Items.Select(i => i.Image).OfType<FrameRef>())
            if (!kept.ContainsKey(r.Id) && (images.GetValueOrDefault(r.Id) ?? Frames.Source(r)) is { } img) kept[r.Id] = img;
        images = kept;
        // 고른 자리와 스크롤 위치를 지키려고 달라진 카드만 바꾼다.
        for (var i = 0; i < vm.Items.Length; i++)
        {
            var it = vm.Items[i];
            if (i < grid.Items.Count && grid.Items[i] is FrameworkElement { Tag: HistoryItemVm old } && Same(old, it)) continue;
            if (i < grid.Items.Count) grid.Items[i] = Card(it);
            else grid.Items.Add(Card(it));
        }
        while (grid.Items.Count > vm.Items.Length) grid.Items.RemoveAt(grid.Items.Count - 1);
        if (first) list.Reveal();
        // 첫 쪽이 창을 다 채우지 못하면 스크롤이 생기지 않아 이어 받을 기회가 없다.
        grid.DispatcherQueue.TryEnqueue(More);
    }

    private static bool Same(HistoryItemVm a, HistoryItemVm b) =>
        a.Id == b.Id && a.Image == b.Image && a.Title == b.Title && a.Subtitle == b.Subtitle && a.Kept == b.Kept && a.Menu.SequenceEqual(b.Menu);

    private ComboBox Filter(string action, string[][] options, string now) =>
        Ui.Choice(now, options.Where(o => o.Length == 2).Select(o => (o[0], o[1])), action, v => History(action, v));

    private PlainWindow Create()
    {
        query.TextChanged += (_, _) => { if (query.Text != vm.Query) History("query", query.Text); };
        var top = Ui.Split(query, filters);
        message.HorizontalAlignment = HorizontalAlignment.Center;
        var root = new Grid { RowSpacing = Tokens.Get("space.2"), Padding = new Thickness(Tokens.Get("space.3")) };
        FrameworkElement[] rows = [top, message, grid];
        for (var i = 0; i < rows.Length; i++)
        {
            root.RowDefinitions.Add(new() { Height = i == 2 ? new GridLength(1, GridUnitType.Star) : GridLength.Auto });
            Grid.SetRow(rows[i], i);
            root.Children.Add(rows[i]);
        }
        grid.DoubleTapped += (_, _) => Open();
        grid.KeyDown += (_, e) => { if (e.Key == VirtualKey.Enter) { Open(); e.Handled = true; } };
        grid.Loaded += (_, _) => { if (Scroller(grid) is { } s) s.ViewChanged += (_, _) => More(); };
        var w = new PlainWindow(Tokens.Get("capture.editor.width"), Tokens.Get("capture.editor.height"), () => bridge.Capture("history", new() { ["action"] = "close" }));
        Ui.SetContent(w, root);
        return w;
    }

    private void Open()
    {
        if ((grid.SelectedItem as FrameworkElement)?.Tag is HistoryItemVm i) Item(i.Id, i.Menu.FirstOrDefault()?.Id ?? "annotate");
    }

    /// 끝에 가까우면 이어 받는다. 같은 길이에서 두 번 청하지 않는다.
    private void More()
    {
        if (!vm.More || asked == vm.Items.Length || Scroller(grid) is not { } s) return;
        if (s.VerticalOffset + s.ViewportHeight * 1.5 < s.ExtentHeight) return;
        asked = vm.Items.Length;
        bridge.Capture("history", new() { ["action"] = "more" });
    }

    private static ScrollViewer? Scroller(DependencyObject e)
    {
        if (e is ScrollViewer s) return s;
        for (var i = 0; i < VisualTreeHelper.GetChildrenCount(e); i++)
            if (Scroller(VisualTreeHelper.GetChild(e, i)) is { } found) return found;
        return null;
    }

    private FrameworkElement Card(HistoryItemVm i)
    {
        var width = Tokens.Get("capture.thumb.width");
        var picture = new Grid { Height = Tokens.Get("capture.thumb.max_height") / 1.5, Background = Ui.Tint(0.06), CornerRadius = new CornerRadius(Tokens.Get("radius.small")) };
        if (i.Image is { } r && images.TryGetValue(r.Id, out var src)) picture.Children.Add(new Image { Source = src, Stretch = Stretch.Uniform });
        if (i.Kept)
        {
            var star = Icons.Element("icon.capture.keep", Tokens.Get("capture.button.icon"));
            (star.HorizontalAlignment, star.VerticalAlignment, star.Margin) = (HorizontalAlignment.Right, VerticalAlignment.Top, new Thickness(Tokens.Get("space.1")));
            picture.Children.Add(star);
        }
        var col = Ui.Column(2, picture, Ui.Text(i.Title, "caption", wrap: false), Ui.Text(i.Subtitle, "caption", 0.65, wrap: false));
        col.Width = width;
        col.Tag = i;
        col.Margin = new Thickness(Tokens.Get("space.1"));
        col.ContextFlyout = CaptureUi.Menu(i.Menu, a => Item(i.Id, a));
        AutomationProperties.SetName(col, $"{i.Title}, {i.Subtitle}");
        return col;
    }
}
