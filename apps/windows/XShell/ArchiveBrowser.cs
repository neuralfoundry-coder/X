// 압축 파일 탐색 창 (specs/04 §7, FR-ARC-030–036).
// 코어는 보이는 근처의 행만 보낸다. 목록을 움직이면 필요한 범위를 다시 달라고 한다.
using System.Diagnostics;
using Microsoft.UI.Input;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Automation;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Data;
using Microsoft.UI.Xaml.Input;
using Windows.ApplicationModel.DataTransfer;
using Windows.Storage;
using Windows.System;
using Windows.UI.Core;

namespace XShell;

internal sealed class ArchiveBrowser
{
    /// 목록의 한 자리. 내용은 화면에 들어올 때 채운다.
    private sealed class Place(int index)
    {
        public int Index { get; } = index;
    }

    private readonly CoreBridge bridge;
    private readonly ArchiveViews owner;
    private readonly ulong id;
    private readonly PlainWindow window;
    private readonly TextBox search = new();
    private readonly Button extract, extractAll;
    private readonly TextBlock notice = Ui.Colored("", "color.status.warning");
    private readonly TextBlock status = Ui.Text("", "caption", 0.65, wrap: false);
    private readonly TextBlock encodingLabel = Ui.Text("", "caption");
    private readonly ComboBox encoding = new();
    private readonly Grid header = new();
    private readonly ListView list = new() { SelectionMode = ListViewSelectionMode.Extended };
    private readonly StackPanel preview = Ui.Column(Tokens.Get("space.2"));
    /// 지금까지 받은 행의 경로. 스크롤로 범위를 벗어난 선택을 잃지 않으려고 둔다.
    private readonly Dictionary<int, string> paths = [];
    private HashSet<string> selected = [];
    private ArchiveBrowserVm? vm;
    private bool applying;
    private int asked = -1;
    /// 끌어낸 항목을 잠깐 푸는 자리. 받는 앱이 언제 다 읽는지 알 수 없어 창을 닫을 때 지운다.
    private string? temp;

    public ArchiveBrowser(CoreBridge bridge, ArchiveViews owner, ulong id)
    {
        (this.bridge, this.owner, this.id) = (bridge, owner, id);
        extract = Ui.Button("", ExtractSelected);
        extractAll = Ui.Button("", () => Send("extract_all"));
        window = new PlainWindow(Tokens.Get("archive.browser.width"), Tokens.Get("archive.browser.height"), () => Send("close"));
        Build();
    }

    private void Send(string intent, params (string Key, object? Value)[] more)
    {
        var d = new Dictionary<string, object?> { ["id"] = id, ["intent"] = intent };
        foreach (var (k, v) in more) d[k] = v;
        bridge.Module("archive", "browser", d);
    }

    private void Build()
    {
        double s2 = Tokens.Get("space.2"), s3 = Tokens.Get("space.3");
        search.TextChanged += (_, _) => { if (!applying && search.Text != vm?.Search) Send("search", ("text", search.Text)); };
        encoding.SelectionChanged += (_, _) =>
        {
            if (!applying && encoding.SelectedIndex >= 0 && vm is { } v) Send("encoding", ("value", v.Encodings[encoding.SelectedIndex].Value));
        };
        list.ItemContainerStyle = new Style(typeof(ListViewItem))
        {
            Setters =
            {
                new Setter(FrameworkElement.MinHeightProperty, Tokens.Get("archive.browser.row_height")),
                new Setter(Control.PaddingProperty, new Thickness(s2, 0, s2, 0)),
                new Setter(Control.HorizontalContentAlignmentProperty, HorizontalAlignment.Stretch),
            },
        };
        list.ContainerContentChanging += Fill;
        list.SelectionChanged += (_, _) => Selected();
        list.DoubleTapped += (_, e) =>
        {
            if ((e.OriginalSource as FrameworkElement) is { } x && Under(x) is { } row) Send("open", ("path", row.Path));
        };
        list.PreviewKeyDown += Key;
        list.CanDragItems = true;
        list.DragItemsStarting += Drag;

        var top = Ui.Split(search, Ui.Row(s2, extract, extractAll));
        var middle = Ui.Split(Table(), new ScrollViewer { Content = preview });
        var bottom = Ui.Split(status, Ui.Row(s2, encodingLabel, encoding));
        var root = new Grid { RowSpacing = s2, Padding = new Thickness(s3) };
        FrameworkElement[] rows = [top, notice, middle, bottom];
        for (var i = 0; i < rows.Length; i++)
        {
            root.RowDefinitions.Add(new() { Height = i == 2 ? new GridLength(1, GridUnitType.Star) : GridLength.Auto });
            Grid.SetRow(rows[i], i);
            root.Children.Add(rows[i]);
        }
        var find = new KeyboardAccelerator { Key = VirtualKey.F, Modifiers = VirtualKeyModifiers.Control };
        find.Invoked += (_, e) => { e.Handled = true; search.Focus(FocusState.Keyboard); };
        root.KeyboardAccelerators.Add(find);
        root.KeyboardAcceleratorPlacementMode = KeyboardAcceleratorPlacementMode.Hidden;
        Ui.SetContent(window, root);
    }

    private Grid Table()
    {
        var g = new Grid();
        g.RowDefinitions.Add(new() { Height = GridLength.Auto });
        g.RowDefinitions.Add(new() { Height = new GridLength(1, GridUnitType.Star) });
        Grid.SetRow(list, 1);
        g.Children.Add(header);
        g.Children.Add(list);
        return g;
    }

    public void Dismiss()
    {
        vm = null;
        window.Discard();
        if (temp is not { } t) return;
        // 받는 앱이 아직 쥐고 있으면 남는다. 임시 폴더라 시스템이 정리한다.
        try { Directory.Delete(t, recursive: true); }
        catch (Exception e) when (e is IOException or UnauthorizedAccessException) { Debug.WriteLine($"X: 임시 폴더를 지우지 못함 0x{e.HResult:X8}"); }
    }

    // ── 뷰 모델 반영 ──

    public void Apply(ArchiveBrowserVm next)
    {
        applying = true;
        var old = vm;
        vm = next;
        asked = -1;
        window.Title = next.Title;
        notice.Text = next.Notice;
        notice.Visibility = next.Notice.Length > 0 ? Visibility.Visible : Visibility.Collapsed;
        search.PlaceholderText = next.SearchLabel;
        AutomationProperties.SetName(search, next.SearchLabel);
        // 입력하는 동안에는 늦게 온 글자로 덮지 않는다.
        if (search.FocusState == FocusState.Unfocused) search.Text = next.Search;
        (extract.Content, extractAll.Content, status.Text) = (next.ExtractSelected, next.ExtractAll, next.Status);
        Header(next);

        // 순서가 달라졌으면 모아 둔 경로는 맞지 않는다.
        var moved = next.Rows.Where((r, i) => paths.TryGetValue(next.Offset + i, out var p) && p != r.Path).Any();
        if (moved || old?.Total != next.Total || old.Sort != next.Sort || old.Descending != next.Descending) paths.Clear();
        for (var i = 0; i < next.Rows.Length; i++) paths[next.Offset + i] = next.Rows[i].Path;
        if (moved || old?.Total != next.Total)
        {
            if (old?.Total != next.Total) list.ItemsSource = Enumerable.Range(0, next.Total).Select(i => new Place(i)).ToList();
            list.DeselectRange(new ItemIndexRange(0, (uint)Math.Max(next.Total, 1)));
            foreach (var (i, p) in paths) if (selected.Contains(p)) list.SelectRange(new ItemIndexRange(i, 1));
        }
        Refresh();
        Buttons();

        var shown = next.Encodings.Length > 0 ? Visibility.Visible : Visibility.Collapsed;
        (encodingLabel.Text, encodingLabel.Visibility, encoding.Visibility) = (next.EncodingLabel, shown, shown);
        AutomationProperties.SetName(encoding, next.EncodingLabel);
        if (old is null || !old.Encodings.Select(o => (o.Value, o.Label)).SequenceEqual(next.Encodings.Select(o => (o.Value, o.Label))))
            encoding.ItemsSource = next.Encodings.Select(o => o.Label).ToList();
        encoding.SelectedIndex = Array.FindIndex(next.Encodings, o => o.Value == next.Encoding);
        if (old is null || old.Preview != next.Preview) Preview(next.Preview);
        applying = false;
        if (window.Shown) return;
        window.Reveal();
        list.Focus(FocusState.Programmatic);
    }

    private static GridLength Width(string column) => column switch
    {
        "name" => new GridLength(1, GridUnitType.Star),
        "modified" => new GridLength(140),
        "encrypted" => new GridLength(56),
        _ => new GridLength(88),
    };

    private static Grid Columns(ArchiveBrowserVm v)
    {
        var g = new Grid { ColumnSpacing = Tokens.Get("space.2") };
        foreach (var c in v.Columns) g.ColumnDefinitions.Add(new() { Width = Width(c.Id) });
        return g;
    }

    private void Header(ArchiveBrowserVm v)
    {
        var g = Columns(v);
        g.Padding = new Thickness(Tokens.Get("space.2"), 0, Tokens.Get("space.2"), 0);
        for (var i = 0; i < v.Columns.Length; i++)
        {
            var c = v.Columns[i];
            var mark = c.Id != v.Sort ? "" : v.Descending ? " ↓" : " ↑";
            var b = Ui.Button(c.Label + mark, () => Send("sort", ("column", c.Id)));
            (b.Background, b.BorderThickness, b.Padding) = (Ui.Tint(0), new Thickness(0), new Thickness(0));
            Grid.SetColumn(b, i);
            g.Children.Add(b);
        }
        header.Children.Clear();
        header.Children.Add(g);
    }

    private void Preview(ArchivePreviewVm? p)
    {
        preview.Children.Clear();
        preview.Width = p is null ? 0 : Tokens.Get("archive.preview.width");
        if (p is null) return;
        preview.Children.Add(Ui.Text(p.Title, bold: true));
        if (p.Note.Length > 0) preview.Children.Add(Ui.Text(p.Note, "caption", 0.65));
        if (Picture(p) is { } image)
        {
            var v = new Image { Source = image, MaxWidth = Tokens.Get("archive.preview.width"), Stretch = Microsoft.UI.Xaml.Media.Stretch.Uniform };
            AutomationProperties.SetName(v, p.Title);
            preview.Children.Add(v);
        }
        if (p.Text.Length > 0)
        {
            var t = Ui.Text(p.Text, "mono");
            t.IsTextSelectionEnabled = true;
            preview.Children.Add(t);
        }
    }

    /// 워커가 해석한 픽셀만 받는다. 원본 이미지 파일은 여기서 해석하지 않는다 (FR-ARC-070).
    private static Microsoft.UI.Xaml.Media.Imaging.WriteableBitmap? Picture(ArchivePreviewVm p)
    {
        if (p.Width <= 0 || p.Height <= 0) return null;
        var d = new byte[p.Rgba.Length];
        if (!Convert.TryFromBase64String(p.Rgba, d, out var n) || n != (long)p.Width * p.Height * 4) return null;
        // XAML은 알파를 곱한 BGRA를 받는다.
        for (var i = 0; i < n; i += 4)
        {
            int a = d[i + 3], r = d[i];
            d[i] = (byte)(d[i + 2] * a / 255);
            d[i + 1] = (byte)(d[i + 1] * a / 255);
            d[i + 2] = (byte)(r * a / 255);
        }
        return Frames.Source(d[..n], p.Width, p.Height);
    }

    // ── 행 ──

    private ArchiveEntryVm? Entry(int i) => vm is { } v && i >= v.Offset && i - v.Offset < v.Rows.Length ? v.Rows[i - v.Offset] : null;

    /// 누른 자리의 행.
    private ArchiveEntryVm? Under(DependencyObject? e)
    {
        for (; e is not null; e = Microsoft.UI.Xaml.Media.VisualTreeHelper.GetParent(e))
            if (e is ListViewItem i) return Entry(list.IndexFromContainer(i));
        return null;
    }

    private void Fill(ListViewBase s, ContainerContentChangingEventArgs e)
    {
        e.Handled = true;
        if (e.InRecycleQueue) return;
        Fill((ListViewItem)e.ItemContainer, e.ItemIndex);
        // 받은 범위를 벗어났다. 답이 오기 전에는 한 번만 묻는다.
        if (Entry(e.ItemIndex) is not null || asked >= 0) return;
        asked = e.ItemIndex;
        list.DispatcherQueue.TryEnqueue(Ask_);
    }

    private void Ask_()
    {
        if (asked < 0) return;
        // 빠르게 움직이는 동안 지나간 자리가 아니라 지금 보이는 자리를 묻는다.
        if (list.ItemsPanelRoot is ItemsStackPanel { FirstVisibleIndex: >= 0 } p) asked = p.FirstVisibleIndex;
        Send("range", ("offset", asked));
    }

    private void Refresh()
    {
        if (list.ItemsPanelRoot is not ItemsStackPanel { FirstCacheIndex: >= 0 } p) return;
        for (var i = p.FirstCacheIndex; i <= p.LastCacheIndex; i++)
            if (list.ContainerFromIndex(i) is ListViewItem c) Fill(c, i);
    }

    private void Fill(ListViewItem at, int index)
    {
        // 행을 그리는 틀이 없으므로 담는 것의 내용을 바로 바꾼다.
        if (vm is not { } v || Entry(index) is not { } r)
        {
            at.Content = null;
            return;
        }
        double s1 = Tokens.Get("space.1");
        var g = Columns(v);
        for (var i = 0; i < v.Columns.Length; i++)
        {
            FrameworkElement? cell = v.Columns[i].Id switch
            {
                "name" => Name(r, s1),
                "size" => Right(r.Size),
                "packed" => Right(r.Packed),
                "modified" => Ui.Text(r.Modified, "caption", wrap: false),
                "encrypted" when r.Encrypted => Icons.Element("icon.archive.lock", 14),
                _ => null,
            };
            if (cell is null) continue;
            Grid.SetColumn(cell, i);
            g.Children.Add(cell);
        }
        at.Content = g;
        at.IsEnabled = true;
        AutomationProperties.SetName(at, string.Join(", ", new[] { r.Name, r.Size, r.Modified, r.Encrypted ? v.Columns.FirstOrDefault(c => c.Id == "encrypted")?.Label ?? "" : "", r.Warning }.Where(t => t.Length > 0)));
        AutomationProperties.SetPositionInSet(at, index + 1);
        AutomationProperties.SetSizeOfSet(at, v.Total);
    }

    private static TextBlock Right(string s)
    {
        var t = Ui.Text(s, "caption", wrap: false);
        t.HorizontalAlignment = HorizontalAlignment.Right;
        return t;
    }

    private Grid Name(ArchiveEntryVm r, double s1)
    {
        var arrow = Ui.IconButton(r.Expanded ? "\uE70D" : "\uE76C", r.Name, () => Send("toggle", ("path", r.Path)));
        (arrow.Background, arrow.BorderThickness, arrow.Padding, arrow.MinWidth) = (Ui.Tint(0), new Thickness(0), new Thickness(s1), 0);
        ((FontIcon)arrow.Content).FontSize = 10;
        (arrow.Opacity, arrow.IsEnabled, arrow.IsTabStop) = (r.Dir ? 1 : 0, r.Dir, false);
        var left = Ui.Row(s1, arrow, Icons.Element(r.Icon, 16));
        left.Margin = new Thickness(Math.Min(r.Depth, 32) * Tokens.Get("space.4"), 0, 0, 0);
        FrameworkElement? warn = null;
        if (r.Warning.Length > 0)
        {
            warn = Icons.Element("icon.warning", 14);
            ToolTipService.SetToolTip(warn, r.Warning);
        }
        var g = Ui.Split(Ui.Text(r.Name, wrap: false), warn);
        g.ColumnDefinitions.Insert(0, new() { Width = GridLength.Auto });
        foreach (var c in g.Children.Cast<FrameworkElement>()) Grid.SetColumn(c, Grid.GetColumn(c) + 1);
        g.ColumnSpacing = s1;
        g.Children.Add(left);
        return g;
    }

    // ── 선택과 동작 ──

    private IEnumerable<int> Indexes() => list.SelectedRanges.SelectMany(r => Enumerable.Range(r.FirstIndex, (int)r.Length));
    private int Count() => list.SelectedRanges.Sum(r => (int)r.Length);

    /// 아직 받지 못한 행이 섞인 선택으로는 풀지 않는다. 일부만 풀리고도 다 푼 것처럼 보이기 때문이다.
    private bool Complete() => Count() is > 0 and var n && n <= paths.Count && Indexes().All(paths.ContainsKey);
    private bool Everything() => vm is { Search.Length: 0, Total: > 0 } v && Count() == v.Total;
    private void Buttons() => extract.IsEnabled = Everything() || Complete();

    private void Selected()
    {
        if (applying) return;
        selected = Count() <= paths.Count || Everything() ? Indexes().Where(paths.ContainsKey).Select(i => paths[i]).ToHashSet() : [];
        Buttons();
        Send("select", ("paths", selected.ToArray()));
    }

    private void ExtractSelected()
    {
        if (Everything()) Send("extract_all");
        else if (Complete()) Send("extract", ("paths", selected.ToArray()));
    }

    private void Key(object s, KeyRoutedEventArgs e)
    {
        if (InputKeyboardSource.GetKeyStateForCurrentThread(VirtualKey.Control).HasFlag(CoreVirtualKeyStates.Down)) return;
        var one = list.SelectedIndex >= 0 ? Entry(list.SelectedIndex) : null;
        switch (e.Key)
        {
            case VirtualKey.Space when one is not null:
                if (vm?.Preview?.Path == one.Path) Send("close_preview");
                else Send("preview", ("path", one.Path));
                break;
            case VirtualKey.Enter: ExtractSelected(); break;
            case VirtualKey.Left when one is { Expanded: true }:
            case VirtualKey.Right when one is { Dir: true, Expanded: false }:
                Send("toggle", ("path", one!.Path));
                break;
            default: return;
        }
        e.Handled = true;
    }

    // ── 밖으로 끌어내기 (FR-ARC-034) ──

    /// 받는 앱이 파일을 달라고 할 때 임시 폴더에 풀어서 준다.
    private void Drag(object s, DragItemsStartingEventArgs e)
    {
        var rows = e.Items.OfType<Place>().Select(p => Entry(p.Index)).ToList();
        // 아직 받지 못했거나 풀 수 없는 항목이 섞였으면 끌지 않는다.
        if (rows.Count == 0 || rows.Any(r => r is null || r.Warning.Length > 0))
        {
            e.Cancel = true;
            return;
        }
        e.Data.RequestedOperation = DataPackageOperation.Copy;
        e.Data.SetDataProvider(StandardDataFormats.StorageItems, async request =>
        {
            var wait = request.GetDeferral();
            try
            {
                temp ??= Directory.CreateTempSubdirectory("x-drag-").FullName;
                // 이름이 같은 항목이 서로 다른 폴더에서 올 수 있어 끌 때마다, 항목마다 자리를 따로 둔다.
                var got = new List<IStorageItem>();
                foreach (var r in rows)
                {
                    var dir = Directory.CreateDirectory(Path.Combine(temp, Guid.NewGuid().ToString("N"))).FullName;
                    var to = Path.Combine(dir, Path.GetFileName(r!.Path.TrimEnd('/')));
                    if (!await owner.Promise(id, r.Path, to)) return;
                    got.Add(r.Dir ? await StorageFolder.GetFolderFromPathAsync(to) : await StorageFile.GetFileFromPathAsync(to));
                }
                request.SetData(got);
            }
            catch (Exception x) when (x is IOException or UnauthorizedAccessException or System.Runtime.InteropServices.COMException)
            {
                Debug.WriteLine($"X: 끌어낸 항목을 만들지 못함 0x{x.HResult:X8}");
            }
            finally { wait.Complete(); }
        });
    }
}
