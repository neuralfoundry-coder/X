// 팔레트 (06 팔레트, specs/01 §7). 숨겨 둔 창을 미리 만들어 둔다 (FR-LAU-001).
using Microsoft.UI.Text;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Automation;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Documents;
using Microsoft.UI.Xaml.Input;
using Windows.System;

namespace XShell;

/// 팔레트와 항목 검색이 함께 쓰는 결과 줄.
public static class PaletteRow
{
    public static Border Make(RowVm r, bool selected, Action click)
    {
        var enabled = r.DisabledReason is null;
        var title = Ui.Text("", opacity: enabled ? 1 : 0.5, wrap: false);
        Highlight(title, r);
        var sub = r.DisabledReason ?? r.Subtitle;
        var texts = Ui.Column(0, title, sub.Length > 0 ? Ui.Text(sub, "caption", 0.65, wrap: false) : null);
        texts.VerticalAlignment = VerticalAlignment.Center;
        var g = new Grid { ColumnSpacing = Tokens.Get("space.3") };
        g.ColumnDefinitions.Add(new() { Width = GridLength.Auto });
        g.ColumnDefinitions.Add(new() { Width = new GridLength(1, GridUnitType.Star) });
        g.ColumnDefinitions.Add(new() { Width = GridLength.Auto });
        var accessory = Ui.Text(string.Join("  ", new[] { r.Shortcut, r.Badge, r.Source }.Where(s => s.Length > 0)), "caption", 0.5, wrap: false);
        Grid.SetColumn(texts, 1);
        Grid.SetColumn(accessory, 2);
        g.Children.Add(Icons.Element(r.Icon, Tokens.Get("palette.icon.size")));
        g.Children.Add(texts);
        g.Children.Add(accessory);
        var b = new Border
        {
            Child = g,
            Height = Tokens.Get("palette.row.height"),
            Padding = new Thickness(Tokens.Get("space.3"), 0, Tokens.Get("space.3"), 0),
            Margin = new Thickness(Tokens.Get("space.2"), 1, Tokens.Get("space.2"), 1),
            CornerRadius = new CornerRadius(Tokens.Get("radius.small")),
            Background = selected ? Ui.AccentTint(0.35) : Ui.Tint(0),
        };
        AutomationProperties.SetName(b, sub.Length > 0 ? $"{r.Title}, {sub}" : r.Title);
        b.Tapped += (_, _) => click();
        return b;
    }

    /// 강조 구간은 유니코드 글자(코드 포인트) 단위로 온다.
    private static void Highlight(TextBlock t, RowVm r)
    {
        var runes = r.Title.EnumerateRunes().ToArray();
        var bold = new bool[runes.Length];
        foreach (var h in r.Highlight)
            if (h.Length == 2)
                for (var i = Math.Max(h[0], 0); i < Math.Min(h[1], runes.Length); i++) bold[i] = true;
        for (var i = 0; i < runes.Length;)
        {
            var j = i;
            while (j < runes.Length && bold[j] == bold[i]) j++;
            t.Inlines.Add(new Run
            {
                Text = string.Concat(runes[i..j]),
                FontWeight = bold[i] ? FontWeights.Bold : FontWeights.Normal,
            });
            i = j;
        }
    }
}

public sealed class PaletteView : PopupWindow
{
    private readonly CoreBridge bridge;
    private readonly TextBox field = new() { BorderThickness = new Thickness(0), Background = Ui.Tint(0), FontSize = Tokens.Get("type.input.size") };
    private readonly TextBlock chip = Ui.Text("", "caption", 0.8, wrap: false);
    private readonly StackPanel list = new();
    private readonly TextBlock message = Ui.Text("", opacity: 0.65);
    private readonly TextBlock footer = Ui.Text("", "caption", 0.5, wrap: false);
    private readonly StackPanel preview = new() { Spacing = Tokens.Get("space.2"), Padding = new Thickness(Tokens.Get("space.3")) };
    private PreviewVm? shown;
    private PaletteVm vm = new();
    private ulong generation;
    private bool composing, applying;
    private nint previous, monitor;
    private double height;

    public PaletteView(CoreBridge bridge) : base(activates: true)
    {
        this.bridge = bridge;
        AutomationProperties.SetName(field, Strings.Palette);
        AutomationProperties.SetLiveSetting(message, Microsoft.UI.Xaml.Automation.Peers.AutomationLiveSetting.Polite);
        message.HorizontalAlignment = footer.HorizontalAlignment = HorizontalAlignment.Center;
        var top = new Grid { ColumnSpacing = Tokens.Get("space.2"), MinHeight = Tokens.Get("palette.input.height"), Padding = new Thickness(Tokens.Get("space.3"), 0, Tokens.Get("space.3"), 0) };
        top.ColumnDefinitions.Add(new() { Width = GridLength.Auto });
        top.ColumnDefinitions.Add(new() { Width = new GridLength(1, GridUnitType.Star) });
        field.VerticalAlignment = VerticalAlignment.Center;
        Grid.SetColumn(field, 1);
        top.Children.Add(chip);
        top.Children.Add(field);
        var body = new Grid();
        body.ColumnDefinitions.Add(new() { Width = new GridLength(1, GridUnitType.Star) });
        body.ColumnDefinitions.Add(new() { Width = GridLength.Auto });
        preview.Width = Tokens.Get("palette.width") * 0.42;
        Grid.SetColumn(preview, 1);
        body.Children.Add(new ScrollViewer { Content = list, VerticalAlignment = VerticalAlignment.Top });
        body.Children.Add(preview);
        var root = new Grid { RowSpacing = Tokens.Get("space.1"), Padding = new Thickness(0, 0, 0, Tokens.Get("space.2")) };
        foreach (var h in new[] { GridLength.Auto, GridLength.Auto, new GridLength(1, GridUnitType.Star), GridLength.Auto })
            root.RowDefinitions.Add(new() { Height = h });
        FrameworkElement[] parts = [top, message, body, footer];
        for (var i = 0; i < parts.Length; i++)
        {
            Grid.SetRow(parts[i], i);
            root.Children.Add(parts[i]);
        }
        Ui.SetContent(this, root);

        field.TextCompositionStarted += (_, _) => composing = true;
        field.TextCompositionEnded += (_, _) => composing = false;
        // 조합 중인 글자도 포함해 보낸다 (FR-LAU-031).
        field.TextChanged += (_, _) =>
        {
            if (!applying && field.Text != vm.Query) SendQuery();
        };
        field.PreviewKeyDown += Key;
        Activated += (_, e) =>
        {
            if (e.WindowActivationState == WindowActivationState.Deactivated && Shown && !vm.KeepOnBlur)
                bridge.Palette(new() { ["intent"] = "close" });
        };
    }

    private void SendQuery() =>
        bridge.Palette(new() { ["intent"] = "query_changed", ["text"] = field.Text, ["composing"] = composing });

    public void Apply(PaletteVm next)
    {
        if (next.Generation < generation) return; // 낮은 세대는 버린다
        generation = next.Generation;
        vm = next;
        if (!vm.Visible)
        {
            Close_();
            return;
        }
        if (field.Text != vm.Query && !composing)
        {
            applying = true;
            field.Text = vm.Query;
            field.SelectionStart = field.Text.Length;
            // TextChanged는 나중에 온다.
            DispatcherQueue.TryEnqueue(() => applying = false);
        }
        field.PlaceholderText = vm.Placeholder;
        chip.Text = vm.Mode.Mode switch { "args" => $"{vm.Mode.Chip} › {vm.Mode.ArgLabel}", "sub" => vm.Mode.Title, _ => "" };
        chip.Visibility = chip.Text.Length > 0 ? Visibility.Visible : Visibility.Collapsed;

        var rows = vm.Actions ?? Rows;
        // 구획 제목은 첫 행 앞에 넣는다. 창에 다 들어가지 않으면 행을 우선한다.
        var heading = Tokens.Get("space.4") + Tokens.Get("space.1");
        var fixedHeight = Tokens.Get("palette.input.height") + (vm.Message is null ? 0 : 28) + 34;
        var titles = new Dictionary<int, string>();
        var used = 0;
        foreach (var s in vm.Actions is null ? vm.Sections : [])
        {
            if (s.Title.Length > 0 && s.Rows.Length > 0) titles[used] = s.Title;
            used += s.Rows.Length;
        }
        var line = Tokens.Get("palette.row.height") + 2;
        if (fixedHeight + rows.Length * line + titles.Count * heading > Tokens.Get("palette.max_height")) titles.Clear();
        list.Children.Clear();
        FrameworkElement? current = null;
        for (var i = 0; i < rows.Length; i++)
        {
            if (titles.TryGetValue(i, out var t))
            {
                var head = Ui.Text(t, "caption", 0.65, wrap: false);
                (head.Height, head.Margin) = (heading, new Thickness(Tokens.Get("space.4"), 0, 0, 0));
                AutomationProperties.SetHeadingLevel(head, Microsoft.UI.Xaml.Automation.Peers.AutomationHeadingLevel.Level2);
                list.Children.Add(head);
            }
            var id = rows[i].Id;
            var row = PaletteRow.Make(rows[i], i == vm.Selected, () => bridge.Palette(new() { ["intent"] = "activate_row", ["id"] = id }));
            if (i == vm.Selected) current = row;
            list.Children.Add(row);
        }
        current?.StartBringIntoView();
        message.Text = vm.Message ?? "";
        message.Visibility = vm.Message is null ? Visibility.Collapsed : Visibility.Visible;
        footer.Text = string.Join("    ", vm.Footer.Select(h => $"{h.Keys} {h.Label}"));
        ShowPreview(vm.Actions is null ? vm.Preview : null);

        var side = preview.Visibility == Visibility.Visible ? Measure(preview, preview.Width) : 0;
        var h = Math.Min(Tokens.Get("palette.max_height"), fixedHeight + Math.Max(rows.Length * line + titles.Count * heading, side));
        // 열려 있는 동안 창 높이를 줄이지 않는다.
        height = Shown ? Math.Max(h, height) : Math.Max(h, 120);
        Open();
        if (vm.Selected < rows.Length && vm.Selected >= 0) Ui.Announce(field, rows[vm.Selected].Title);
    }

    private RowVm[] Rows => vm.Sections.SelectMany(s => s.Rows).ToArray();

    /// 견본, 이미지, 본문, 정보 (FR-LAU-009, FR-LAU-083).
    private void ShowPreview(PreviewVm? p)
    {
        preview.Visibility = p is null ? Visibility.Collapsed : Visibility.Visible;
        // 배열은 참조로 비교되므로 이미지가 있으면 새로 그린다. 섬네일은 경로가 같으면 그대로 둔다.
        if (p is not null && p == shown) return;
        var thumb = p?.ThumbnailPath is { } path && path == shown?.ThumbnailPath ? preview.Children.OfType<Image>().FirstOrDefault() : null;
        shown = p;
        preview.Children.Clear();
        if (p is null) return;
        if (p.Swatch is { } hex && Icons.Hex(hex) is { } color)
            preview.Children.Add(new Border
            {
                Height = Tokens.Get("palette.row.height"), CornerRadius = new CornerRadius(Tokens.Get("radius.small")),
                Background = new Microsoft.UI.Xaml.Media.SolidColorBrush(color),
            });
        if (p.ImagePng is { Length: > 0 } || p.ThumbnailPath is not null)
        {
            var img = thumb ?? new Image { MaxHeight = Tokens.Get("palette.row.height") * 4 };
            preview.Children.Add(img);
            if (thumb is null) Load(img, p);
        }
        if (p.Title.Length > 0) preview.Children.Add(Ui.Text(p.Title, bold: true));
        if (p.Body.Length > 0)
        {
            var b = Ui.Text(p.Body, "mono");
            b.MaxLines = 14;
            preview.Children.Add(b);
        }
        foreach (var m in p.Meta.Where(m => m.Length == 2))
            preview.Children.Add(Ui.Split(Ui.Text(m[0], "caption", 0.65), Ui.Text(m[1], "caption")));
    }

    /// 파일 섬네일은 OS의 섬네일 서비스가 만든다. 늦게 오면 이미 떼어 낸 자리라 보이지 않는다.
    private static async void Load(Image to, PreviewVm p)
    {
        try
        {
            if (p.ImagePng is { Length: > 0 } png)
            {
                to.Source = await Ui.Png(png);
                return;
            }
            var file = await Windows.Storage.StorageFile.GetFileFromPathAsync(p.ThumbnailPath!);
            using var t = await file.GetThumbnailAsync(Windows.Storage.FileProperties.ThumbnailMode.SingleItem, 256);
            if (t is null) return;
            var bmp = new Microsoft.UI.Xaml.Media.Imaging.BitmapImage();
            await bmp.SetSourceAsync(t);
            to.Source = bmp;
        }
        // 폴더이거나, 없어졌거나, 읽을 수 없거나, 깨진 그림이다. 미리보기만 비운다.
        catch (Exception e) when (e is IOException or UnauthorizedAccessException or ArgumentException or System.Runtime.InteropServices.COMException) { }
    }

    /// 활성 창이 있는 디스플레이 가운데, 위에서 1/4 (FR-LAU-002). 열려 있는 동안 디스플레이를 바꾸지 않는다.
    private void Open()
    {
        var first = !Shown;
        if (first)
        {
            previous = Native.GetForegroundWindow();
            monitor = vm.OnPointerDisplay || previous == 0 ? Native.PointerMonitor() : Native.MonitorFromWindow(previous, 2);
        }
        var (work, _, scale) = Native.Monitor(monitor);
        int w = (int)(Tokens.Get("palette.width") * scale), h = (int)(height * scale);
        ShowAt(new(work.X + (work.Width - w) / 2, work.Y + (int)(work.Height * Tokens.Get("palette.top_ratio")), w, h), first);
        if (!first) return;
        composing = false;
        field.Focus(FocusState.Programmatic);
        field.SelectAll();
    }

    private void Close_()
    {
        if (!Shown) return;
        // 사용자가 다른 창을 눌러 닫혔으면 포커스를 뺏지 않는다 (FR-LAU-003).
        // 다른 창이 앞으로 오는 중이면 겨루지 않고 비켜 준다.
        var mine = Native.GetForegroundWindow() == Hwnd && !vm.Handoff;
        Dismiss();
        ShowPreview(null);
        if (mine && previous != 0 && Native.IsWindow(previous)) Native.SetForegroundWindow(previous);
        previous = 0;
    }

    private void Key(object s, KeyRoutedEventArgs e)
    {
        var mods = Native.Modifiers();
        bool ctrl = mods.Contains("ctrl"), shift = mods.Contains("shift");
        Dictionary<string, object?>? intent = e.Key switch
        {
            VirtualKey.Up => new() { ["intent"] = "move", ["delta"] = -1 },
            VirtualKey.Down => new() { ["intent"] = "move", ["delta"] = 1 },
            VirtualKey.Tab when shift => new() { ["intent"] = "move", ["delta"] = -1 },
            // 인자 입력으로 들어가거나 제목으로 완성한다 (FR-LAU-005).
            VirtualKey.Tab => new() { ["intent"] = "complete" },
            VirtualKey.Enter => new() { ["intent"] = "activate", ["secondary"] = ctrl },
            VirtualKey.Escape => new() { ["intent"] = "back" },
            VirtualKey.K when ctrl => new() { ["intent"] = "toggle_actions" },
            >= VirtualKey.Number1 and <= VirtualKey.Number9 when ctrl && e.Key - VirtualKey.Number1 < Rows.Length =>
                new() { ["intent"] = "activate_row", ["id"] = Rows[e.Key - VirtualKey.Number1].Id },
            _ => null,
        };
        if (intent is not null)
        {
            // 조합 중 Enter는 확정과 실행을 한 번에 한다 (FR-LAU-036).
            if (e.Key == VirtualKey.Enter && composing) SendQuery();
            bridge.Palette(intent);
        }
        // VK_OEM_COMMA
        else if (ctrl && (int)e.Key == 0xBC)
        {
            bridge.Invoke("settings.window.open");
            bridge.Palette(new() { ["intent"] = "close" });
        }
        else return;
        e.Handled = true;
    }
}
