// 토큰, 아이콘, 창과 컨트롤 도우미.
using System.Globalization;
using System.Reflection;
using System.Xml.Linq;
using Microsoft.UI.Text;
using Microsoft.UI.Windowing;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Automation;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Media;
using Microsoft.UI.Xaml.Media.Imaging;
using Windows.Graphics;
using Windows.UI;
using Windows.UI.ViewManagement;

namespace XShell;

/// 디자인 토큰 (cargo xtask tokens).
public static class Tokens
{
    private static readonly Dictionary<string, string> Map = Load();

    private static Dictionary<string, string> Load()
    {
        using var s = Assembly.GetExecutingAssembly().GetManifestResourceStream("Tokens.xaml")!;
        XNamespace x = "http://schemas.microsoft.com/winfx/2006/xaml";
        return XDocument.Load(s).Root!.Elements().ToDictionary(e => e.Attribute(x + "Key")!.Value, e => e.Value);
    }

    public static double Get(string key) => double.Parse(Map[key], CultureInfo.InvariantCulture);

    public static Color Color(string key)
    {
        var v = uint.Parse(Map[Ui.Dark ? key + ".dark" : key].AsSpan(1), NumberStyles.HexNumber, CultureInfo.InvariantCulture);
        return Windows.UI.Color.FromArgb((byte)(v >> 24), (byte)(v >> 16), (byte)(v >> 8), (byte)v);
    }

    public static SolidColorBrush Brush(string key) => new(Color(key));
}

/// 의미 아이콘 이름 → Segoe Fluent Icons.
public static class Icons
{
    private static readonly Dictionary<string, string> Map = new()
    {
        ["icon.app"] = "\uECAA", ["icon.x"] = "\uE71D", ["icon.command"] = "\uE756", ["icon.command.undo"] = "\uE7A7",
        ["icon.window"] = "\uE737", ["icon.window.snap-left"] = "\uE90C", ["icon.window.snap-right"] = "\uE90D",
        ["icon.window.left-half"] = "\uE90C", ["icon.window.right-half"] = "\uE90D",
        ["icon.window.snap-top"] = "\uE90E", ["icon.window.top-half"] = "\uE90E",
        ["icon.window.maximize"] = "\uE922", ["icon.window.restore"] = "\uE923", ["icon.window.display"] = "\uE7F4",
        ["icon.window.layout-save"] = "\uE74E", ["icon.window.layout-apply"] = "\uE7C4", ["icon.window.quarter"] = "\uF0E2",
        ["icon.power"] = "\uE945", ["icon.power.awake"] = "\uEC32", ["icon.power.battery"] = "\uE83F", ["icon.power.charge"] = "\uE83E",
        ["icon.power.charge-reset"] = "\uE7A7", ["icon.menubar"] = "\uE700", ["icon.input"] = "\uE962", ["icon.input.scroll"] = "\uEC8F",
        ["icon.monitor"] = "\uE9D9", ["icon.monitor.cpu"] = "\uE950", ["icon.monitor.memory"] = "\uEEA0", ["icon.monitor.network"] = "\uE968",
        ["icon.monitor.disk"] = "\uEDA2", ["icon.monitor.gpu"] = "\uF211", ["icon.monitor.battery"] = "\uE83F",
        ["icon.monitor.temperature"] = "\uE9CA", ["icon.monitor.power"] = "\uE945", ["icon.monitor.process"] = "\uE9D5", ["icon.monitor.files"] = "\uE721", ["icon.folder"] = "\uE8B7",
        ["icon.monitor.history"] = "\uE9D2", ["icon.monitor.alert"] = "\uEA8F", ["icon.monitor.receipt"] = "\uE9F9",
        ["icon.launcher"] = "\uE721", ["icon.launcher.clipboard"] = "\uF0E3", ["icon.launcher.calculator"] = "\uE8EF",
        ["icon.launcher.file"] = "\uE8A5", ["icon.launcher.folder"] = "\uE8B7", ["icon.launcher.web"] = "\uE774",
        ["icon.launcher.actions"] = "\uE712", ["icon.launcher.app"] = "\uECAA", ["icon.launcher.calc"] = "\uE8EF", ["icon.launcher.clip-image"] = "\uE8B9",
        ["icon.launcher.clip-text"] = "\uE8D2", ["icon.launcher.close"] = "\uE711", ["icon.launcher.color"] = "\uE790", ["icon.launcher.link"] = "\uE71B",
        ["icon.launcher.lock"] = "\uE72E", ["icon.launcher.logout"] = "\uF3B1", ["icon.launcher.mute"] = "\uE74F", ["icon.launcher.open"] = "\uE8A7",
        ["icon.launcher.palette"] = "\uE721", ["icon.launcher.paste"] = "\uE77F", ["icon.launcher.pause"] = "\uE769", ["icon.launcher.power"] = "\uE7E8",
        ["icon.launcher.refresh"] = "\uE72C", ["icon.launcher.restart"] = "\uE72C", ["icon.launcher.sleep"] = "\uE708", ["icon.launcher.snippet"] = "\uF7B7",
        ["icon.launcher.trash"] = "\uE74D", ["icon.launcher.window"] = "\uE737", ["icon.module.capture"] = "\uE722", ["icon.module.power"] = "\uE945",
        ["icon.module.window"] = "\uE737", ["icon.capture"] = "\uE722", ["icon.capture.area"] = "\uF407", ["icon.capture.window"] = "\uF7ED",
        ["icon.capture.screen"] = "\uE7F4", ["icon.capture.repeat"] = "\uE72C", ["icon.capture.scroll"] = "\uEC8F", ["icon.capture.record"] = "\uE7C8",
        ["icon.capture.pause"] = "\uE769", ["icon.capture.stop"] = "\uE71A", ["icon.capture.text"] = "\uE8FE", ["icon.capture.color"] = "\uEF3C",
        ["icon.capture.ruler"] = "\uED5E", ["icon.capture.pin"] = "\uE718", ["icon.capture.pin-off"] = "\uE77A", ["icon.capture.click-through"] = "\uE7C9",
        ["icon.capture.original-size"] = "\uE799", ["icon.capture.copy"] = "\uE8C8", ["icon.capture.edit"] = "\uE70F", ["icon.capture.save"] = "\uE74E",
        ["icon.capture.reveal"] = "\uE838", ["icon.capture.upload"] = "\uE898", ["icon.capture.history"] = "\uE81C", ["icon.capture.keep"] = "\uE735",
        ["icon.capture.close"] = "\uE711", ["icon.capture.audio"] = "\uE767", ["icon.capture.microphone"] = "\uE720", ["icon.capture.gif"] = "\uE7AA",
        ["icon.capture.webcam"] = "\uE8B8", ["icon.capture.clicks"] = "\uE815", ["icon.capture.keys"] = "\uE765", ["icon.capture.fill"] = "\uE91F",
        ["icon.capture.bold"] = "\uE8DD", ["icon.capture.redact"] = "\uEE95", ["icon.capture.pixelate"] = "\uF0E2", ["icon.capture.blur"] = "\uEABE",
        ["icon.capture.minus"] = "\uE738", ["icon.capture.plus"] = "\uE710", ["icon.capture.alpha"] = "\uE8D3", ["icon.capture.front"] = "\uE74A",
        ["icon.capture.back"] = "\uE74B", ["icon.capture.duplicate"] = "\uF413", ["icon.capture.redo"] = "\uE7A6", ["icon.capture.tool.select"] = "\uE8B0",
        ["icon.capture.tool.arrow"] = "\uE8AD", ["icon.capture.tool.line"] = "\uE949", ["icon.capture.tool.rect"] = "\uE739", ["icon.capture.tool.ellipse"] = "\uEA3A",
        ["icon.capture.tool.text"] = "\uE8D2", ["icon.capture.tool.bubble"] = "\uE90A", ["icon.capture.tool.step"] = "\uF146", ["icon.capture.tool.redact"] = "\uED1A",
        ["icon.capture.tool.pen"] = "\uE70F", ["icon.capture.tool.highlighter"] = "\uE7E6", ["icon.capture.tool.crop"] = "\uE7A8",
        ["icon.settings"] = "\uE713", ["icon.context"] = "\uE945", ["icon.context.profile"] = "\uE77B", ["icon.context.rule"] = "\uE8AB",
        ["icon.context.log"] = "\uE9D5", ["icon.context.simulator"] = "\uE9E9", ["icon.context.gallery"] = "\uF0E2",
        ["icon.system.lock"] = "\uE72E", ["icon.system.sleep"] = "\uE708", ["icon.system.mute"] = "\uE74F", ["icon.system.restart"] = "\uE72C",
        ["icon.system.shutdown"] = "\uE7E8", ["icon.system.logout"] = "\uF3B1", ["icon.system.trash"] = "\uE74D",
        ["icon.archive"] = "\uE7B8", ["icon.module.archive"] = "\uE7B8", ["icon.archive.create"] = "\uE7B8", ["icon.archive.extract"] = "\uE838",
        ["icon.archive.lock"] = "\uE72E", ["icon.archive.link"] = "\uE71B",
        ["icon.warning"] = "\uE7BA", ["icon.error"] = "\uEA39", ["icon.success"] = "\uE930", ["icon.info"] = "\uE946",
    };

    public const string Font = "Segoe Fluent Icons";

    /// 없는 이름은 접두어 단위로 가장 가까운 것을 쓴다.
    public static string Glyph(string name)
    {
        for (var n = name; n.Length > 0; n = n[..Math.Max(n.LastIndexOf('.'), 0)])
            if (Map.TryGetValue(n, out var g)) return g;
        return "\uEA3A";
    }

    private static readonly Dictionary<string, BitmapImage?> Files = [];

    /// `#RRGGBB[AA]`
    public static Color? Hex(string s)
    {
        if (s.Length is not (7 or 9) || s[0] != '#' || !uint.TryParse(s.AsSpan(1), NumberStyles.HexNumber, CultureInfo.InvariantCulture, out var v)) return null;
        if (s.Length == 7) v = (v << 8) | 0xFF;
        return Color.FromArgb((byte)v, (byte)(v >> 24), (byte)(v >> 16), (byte)(v >> 8));
    }

    public static FrameworkElement Element(string name, double size)
    {
        var i = name.IndexOf(':');
        if (name.StartsWith("color:") && Hex(name[6..]) is { } color)
            return new Border
            {
                Width = size, Height = size, Background = new SolidColorBrush(color), BorderBrush = Ui.Tint(0.25), BorderThickness = new Thickness(1),
                CornerRadius = new CornerRadius(Tokens.Get("radius.small")),
            };
        if (i > 0 && name[..i] is "app" or "file")
        {
            var img = new Image { Width = size, Height = size };
            LoadFile(name[(i + 1)..], img);
            return img;
        }
        return new FontIcon { Glyph = Glyph(name), FontSize = size * 0.8, FontFamily = new FontFamily(Font) };
    }

    /// 파일과 앱의 아이콘. 처음 한 번만 읽고 화면을 막지 않는다.
    private static async void LoadFile(string path, Image target)
    {
        if (!Files.TryGetValue(path, out var bmp))
        {
            var png = await Task.Run(() =>
            {
                try
                {
                    using var icon = System.Drawing.Icon.ExtractAssociatedIcon(path);
                    if (icon is null) return null;
                    using var b = icon.ToBitmap();
                    using var m = new MemoryStream();
                    b.Save(m, System.Drawing.Imaging.ImageFormat.Png);
                    return m.ToArray();
                }
                // 경로가 없거나 스토어 앱의 셸 경로다.
                catch (Exception e) when (e is IOException or ArgumentException or UnauthorizedAccessException) { return null; }
            });
            bmp = png is null ? null : await Ui.Png(png);
            if (Files.Count > 500) Files.Clear();
            Files[path] = bmp;
        }
        target.Source = bmp;
    }
}

public static class Ui
{
    private static readonly UISettings System_ = new();
    private static ElementTheme theme = ElementTheme.Default;
    private static readonly List<WeakReference<Window>> Windows_ = [];

    public static bool Dark => theme switch
    {
        ElementTheme.Dark => true,
        ElementTheme.Light => false,
        _ => System_.GetColorValue(UIColorType.Background) is { R: < 128 },
    };

    public static Color Accent => System_.GetColorValue(UIColorType.Accent);

    public static bool ReducedMotion(string preference) =>
        preference == "reduced" || (preference != "full" && !System_.AnimationsEnabled);

    public static void SetTheme(ElementTheme t)
    {
        theme = t;
        foreach (var r in Windows_)
            if (r.TryGetTarget(out var w) && w.Content is FrameworkElement e) e.RequestedTheme = t;
    }

    public static void Track(Window w)
    {
        Windows_.RemoveAll(r => !r.TryGetTarget(out _));
        Windows_.Add(new(w));
    }

    public static void SetContent(Window w, FrameworkElement e)
    {
        e.RequestedTheme = theme;
        w.Content = e;
    }

    public static async Task<BitmapImage> Png(byte[] data)
    {
        var b = new BitmapImage();
        using var s = new MemoryStream(data);
        await b.SetSourceAsync(s.AsRandomAccessStream());
        return b;
    }

    // ── 컨트롤 ──

    public static TextBlock Text(string s, string type = "body", double opacity = 1, bool bold = false, bool wrap = true) => new()
    {
        Text = s,
        FontSize = Tokens.Get($"type.{type}.size"),
        Opacity = opacity,
        FontWeight = bold ? FontWeights.SemiBold : FontWeights.Normal,
        TextWrapping = wrap ? TextWrapping.Wrap : TextWrapping.NoWrap,
        TextTrimming = wrap ? TextTrimming.None : TextTrimming.CharacterEllipsis,
        VerticalAlignment = VerticalAlignment.Center,
        FontFamily = type == "mono" ? new FontFamily("Cascadia Mono, Consolas") : FontFamily.XamlAutoFontFamily,
    };

    public static TextBlock Colored(string s, string token)
    {
        var t = Text(s, "caption");
        t.Foreground = Tokens.Brush(token);
        return t;
    }

    public static StackPanel Column(double spacing, params UIElement?[] items) => Stack(Orientation.Vertical, spacing, items);
    public static StackPanel Row(double spacing, params UIElement?[] items) => Stack(Orientation.Horizontal, spacing, items);

    private static StackPanel Stack(Orientation o, double spacing, UIElement?[] items)
    {
        var p = new StackPanel { Orientation = o, Spacing = spacing };
        foreach (var i in items) if (i is not null) p.Children.Add(i);
        return p;
    }

    /// 왼쪽은 남는 폭을 채우고 오른쪽은 제 폭만 쓴다.
    public static Grid Split(UIElement left, UIElement? right)
    {
        var g = new Grid { ColumnSpacing = Tokens.Get("space.3") };
        g.ColumnDefinitions.Add(new() { Width = new GridLength(1, GridUnitType.Star) });
        g.ColumnDefinitions.Add(new() { Width = GridLength.Auto });
        g.Children.Add(left);
        if (right is not null)
        {
            Grid.SetColumn((FrameworkElement)right, 1);
            g.Children.Add(right);
        }
        return g;
    }

    public static Button Button(string label, Action click, bool destructive = false, bool enabled = true)
    {
        var b = new Button { Content = label, IsEnabled = enabled };
        if (destructive) b.Foreground = Tokens.Brush("color.status.critical");
        b.Click += (_, _) => click();
        return b;
    }

    public static Button IconButton(string glyph, string name, Action click)
    {
        var b = new Button { Content = new FontIcon { Glyph = glyph, FontSize = Tokens.Get("type.mono.size") } };
        AutomationProperties.SetName(b, name);
        ToolTipService.SetToolTip(b, name);
        b.Click += (_, _) => click();
        return b;
    }

    public static ToggleSwitch Toggle(bool on, string name, Action<bool> set)
    {
        var t = new ToggleSwitch { IsOn = on, OnContent = "", OffContent = "", MinWidth = 0 };
        AutomationProperties.SetName(t, name);
        t.Toggled += (_, _) => set(t.IsOn);
        return t;
    }

    /// 목록에 없는 값도 보인다. 고르지 않은 것처럼 보이면 안 된다.
    public static ComboBox Choice(string value, IEnumerable<(string Id, string Label)> options, string name, Action<string> pick)
    {
        var all = options.ToList();
        if (all.All(o => o.Id != value)) all.Insert(0, (value, value));
        var c = new ComboBox { ItemsSource = all.Select(o => o.Label).ToList(), SelectedIndex = all.FindIndex(o => o.Id == value) };
        AutomationProperties.SetName(c, name);
        c.SelectionChanged += (_, _) => { if (c.SelectedIndex >= 0) pick(all[c.SelectedIndex].Id); };
        return c;
    }

    /// 입력을 마치면(Enter, 초점 이동) 바뀐 경우에만 한 번 보낸다.
    public static TextBox Field(string value, string name, Action<string> commit, string placeholder = "", bool mono = false)
    {
        var t = new TextBox { Text = value, PlaceholderText = placeholder, MinWidth = Tokens.Get("settings.sidebar.width") };
        if (mono) t.FontFamily = new FontFamily("Cascadia Mono, Consolas");
        AutomationProperties.SetName(t, name);
        var sent = value;
        void Finish()
        {
            if (t.Text == sent) return;
            sent = t.Text;
            commit(sent);
        }
        t.LostFocus += (_, _) => Finish();
        t.KeyDown += (_, e) => { if (e.Key == Windows.System.VirtualKey.Enter) { Finish(); e.Handled = true; } };
        return t;
    }

    /// 숫자 칸. 정수 눈금이면 정수로 보낸다.
    public static NumberBox Number(ControlVm c, string name, Action<string> commit)
    {
        var n = new NumberBox
        {
            Value = c.Number, SmallChange = c.Step > 0 ? c.Step : 1, LargeChange = (c.Step > 0 ? c.Step : 1) * 10,
            SpinButtonPlacementMode = NumberBoxSpinButtonPlacementMode.Compact, ValidationMode = NumberBoxValidationMode.InvalidInputOverwritten,
        };
        if (c.Max > c.Min) (n.Minimum, n.Maximum) = (c.Min, c.Max);
        AutomationProperties.SetName(n, name);
        n.ValueChanged += (_, e) =>
        {
            if (double.IsNaN(e.NewValue) || e.NewValue == e.OldValue) return;
            var whole = c.Step >= 1 && c.Number == Math.Round(c.Number);
            commit(e.NewValue.ToString(whole ? "0" : "0.######", CultureInfo.InvariantCulture));
        };
        return n;
    }

    /// 누르면 고르는 목록이 열리는 단추.
    public static DropDownButton Menu(object content, string name, IEnumerable<(string Label, bool Enabled, bool Checked, Action Run)> items)
    {
        var b = new DropDownButton { Content = content, Flyout = Flyout(items) };
        AutomationProperties.SetName(b, name);
        return b;
    }

    public static MenuFlyout Flyout(IEnumerable<(string Label, bool Enabled, bool Checked, Action Run)> items)
    {
        var f = new MenuFlyout();
        foreach (var (label, enabled, check, run) in items)
        {
            MenuFlyoutItem i = check ? new ToggleMenuFlyoutItem { IsChecked = true } : new MenuFlyoutItem();
            i.Text = label;
            i.IsEnabled = enabled;
            i.Click += (_, _) => run();
            f.Items.Add(i);
        }
        return f;
    }

    public static Border Card(UIElement child) => new()
    {
        Child = child,
        Padding = new Thickness(Tokens.Get("space.3")),
        CornerRadius = new CornerRadius(Tokens.Get("radius.medium")),
        Background = Tint(0.05),
    };

    /// 글자색을 옅게 칠한 바탕.
    public static SolidColorBrush Tint(double alpha)
    {
        var v = (byte)(Dark ? 255 : 0);
        return new(Color.FromArgb((byte)(alpha * 255), v, v, v));
    }

    public static SolidColorBrush AccentTint(double alpha)
    {
        var a = Accent;
        return new(Color.FromArgb((byte)(alpha * 255), a.R, a.G, a.B));
    }

    public static Brush LevelBrush(string level) => level switch
    {
        "critical" => Tokens.Brush("color.status.critical"),
        "warning" => Tokens.Brush("color.status.warning"),
        _ => new SolidColorBrush(Dark ? Color.FromArgb(255, 255, 255, 255) : Color.FromArgb(255, 0, 0, 0)),
    };

    public static void Copy(string s)
    {
        var d = new Windows.ApplicationModel.DataTransfer.DataPackage();
        d.SetText(s);
        Windows.ApplicationModel.DataTransfer.Clipboard.SetContent(d);
    }

    /// 화면 낭독기에 알린다.
    public static void Announce(FrameworkElement on, string text)
    {
        var peer = Microsoft.UI.Xaml.Automation.Peers.FrameworkElementAutomationPeer.FromElement(on)
                   ?? Microsoft.UI.Xaml.Automation.Peers.FrameworkElementAutomationPeer.CreatePeerForElement(on);
        peer?.RaiseNotificationEvent(Microsoft.UI.Xaml.Automation.Peers.AutomationNotificationKind.Other,
            Microsoft.UI.Xaml.Automation.Peers.AutomationNotificationProcessing.MostRecent, text, "x");
    }
}

/// 테두리 없이 위에 뜨는 창 (팔레트, HUD, 패널).
public class PopupWindow : Window
{
    public nint Hwnd { get; }
    public bool Shown { get; private set; }

    public PopupWindow(bool activates)
    {
        Hwnd = WinRT.Interop.WindowNative.GetWindowHandle(this);
        SystemBackdrop = new DesktopAcrylicBackdrop();
        if (AppWindow.Presenter is OverlappedPresenter p)
        {
            p.SetBorderAndTitleBar(true, false);
            p.IsResizable = p.IsMaximizable = p.IsMinimizable = false;
            p.IsAlwaysOnTop = true;
        }
        AppWindow.IsShownInSwitchers = false;
        var ex = Native.GetWindowLongPtrW(Hwnd, Native.GWL_EXSTYLE) | Native.WS_EX_TOOLWINDOW;
        if (!activates) ex |= Native.WS_EX_NOACTIVATE;
        Native.SetWindowLongPtrW(Hwnd, Native.GWL_EXSTYLE, ex);
        // DWMWA_WINDOW_CORNER_PREFERENCE = DWMWCP_ROUND. Windows 10에서는 실패하고 모난 모서리가 된다.
        var round = 2;
        Native.DwmSetWindowAttribute(Hwnd, 33, ref round, sizeof(int));
        Ui.Track(this);
    }

    /// 물리 픽셀 자리에 보인다.
    public void ShowAt(RectInt32 r, bool activate)
    {
        AppWindow.MoveAndResize(r);
        if (!Shown) AppWindow.Show(activate);
        Shown = true;
        if (activate)
        {
            Activate();
            Native.SetForegroundWindow(Hwnd);
        }
    }

    public void Dismiss()
    {
        if (!Shown) return;
        Shown = false;
        AppWindow.Hide();
    }

    /// 이 폭에서 내용의 높이 (DIP).
    protected static double Measure(FrameworkElement e, double width)
    {
        e.Measure(new Windows.Foundation.Size(width, double.PositiveInfinity));
        return e.DesiredSize.Height;
    }
}

/// 뷰 모델이 올 때마다 내용을 갈아 끼우는 자리. 글자를 고치는 중이면 마칠 때까지 미루고, 스크롤 위치는 지킨다.
public sealed class Slot : UserControl
{
    private FrameworkElement? pending;
    private TextBox? waiting;
    private Microsoft.UI.Dispatching.DispatcherQueueTimer? retry;

    private Microsoft.UI.Dispatching.DispatcherQueueTimer Retry()
    {
        var t = DispatcherQueue.CreateTimer();
        t.Interval = TimeSpan.FromMilliseconds(200);
        t.IsRepeating = false;
        t.Tick += (_, _) => Take();
        return t;
    }

    private void Take()
    {
        var p = pending;
        pending = null;
        if (p is not null) Set(p);
    }

    /// 기다리지 않고 바꾼다. 아예 다른 화면일 때 쓴다.
    public void Replace(FrameworkElement next)
    {
        if (waiting is not null) waiting.LostFocus -= Flush;
        waiting = null;
        pending = null;
        Content = next;
    }

    public void Set(FrameworkElement next)
    {
        if (XamlRoot is { } root && Microsoft.UI.Xaml.Input.FocusManager.GetFocusedElement(root) is TextBox t && Inside(t))
        {
            pending = next;
            if (waiting == t) return;
            waiting = t;
            t.LostFocus += Flush;
            return;
        }
        // 펼친 목록이나 메뉴를 닫아 버리지 않는다.
        if (XamlRoot is { } r && VisualTreeHelper.GetOpenPopupsForXamlRoot(r).Count > 0)
        {
            pending = next;
            retry ??= Retry();
            retry.Start();
            return;
        }
        Swap(next);
    }

    private bool Inside(DependencyObject? e)
    {
        for (; e is not null; e = VisualTreeHelper.GetParent(e)) if (ReferenceEquals(e, this)) return true;
        return false;
    }

    private void Flush(object s, RoutedEventArgs e)
    {
        ((TextBox)s).LostFocus -= Flush;
        waiting = null;
        // 초점 이동이 끝나기 전에 나무를 바꾸지 않는다. 그 사이 다른 칸으로 갔으면 다시 미룬다.
        DispatcherQueue.TryEnqueue(Take);
    }

    private void Swap(FrameworkElement next)
    {
        pending = null;
        var offset = Scroller(Content)?.VerticalOffset ?? 0;
        Content = next;
        if (offset > 0 && Scroller(next) is { } v) v.Loaded += (_, _) => v.ChangeView(null, offset, null, true);
    }

    private static ScrollViewer? Scroller(UIElement? e) => e switch
    {
        ScrollViewer s => s,
        Panel p => p.Children.Select(Scroller).FirstOrDefault(x => x is not null),
        Border b => Scroller(b.Child),
        _ => null,
    };
}

/// 제목 표시줄이 있는 보통 창. 닫으면 감추고 알린다.
public class PlainWindow : Window
{
    public bool Shown { get; private set; }
    public nint Hwnd { get; }

    public PlainWindow(double width, double height, Action closed)
    {
        Hwnd = WinRT.Interop.WindowNative.GetWindowHandle(this);
        SystemBackdrop = new MicaBackdrop();
        var (work, _, scale) = Native.Monitor(Native.PointerMonitor());
        int w = Math.Min((int)(width * scale), work.Width), h = Math.Min((int)(height * scale), work.Height);
        AppWindow.MoveAndResize(new(work.X + (work.Width - w) / 2, work.Y + (work.Height - h) / 2, w, h));
        AppWindow.Closing += (_, e) =>
        {
            e.Cancel = true;
            Conceal();
            closed();
        };
        Ui.Track(this);
    }

    public void Reveal(bool activate = true)
    {
        if (!Shown) AppWindow.Show(activate);
        Shown = true;
        if (!activate) return;
        Activate();
        Native.SetForegroundWindow(Hwnd);
    }

    public void Conceal()
    {
        Shown = false;
        AppWindow.Hide();
    }

    /// 내용의 높이에 맞춘다. 떠 있으면 왼쪽 위를 그대로 둔다.
    public void Fit(FrameworkElement content, double width, double max)
    {
        content.Measure(new Windows.Foundation.Size(width, double.PositiveInfinity));
        var (work, _, scale) = Native.Monitor(Shown ? Native.MonitorFromWindow(Hwnd, 2) : Native.PointerMonitor());
        int w = (int)(width * scale), h = Math.Min((int)Math.Ceiling(Math.Min(content.DesiredSize.Height, max) * scale), work.Height);
        AppWindow.ResizeClient(new(w, h));
        if (!Shown) AppWindow.Move(new(work.X + (work.Width - AppWindow.Size.Width) / 2, work.Y + (work.Height - AppWindow.Size.Height) / 2));
    }

    /// 다시 쓰지 않을 창. 닫기 이벤트를 처리하는 중일 수 있어 나중에 버린다.
    public void Discard()
    {
        Conceal();
        DispatcherQueue.TryEnqueue(Close);
    }
}

/// 파일 고르기. 취소하면 `null`이다.
public static class Pick
{
    public static async Task<string?> Save(Window on, string name)
    {
        var ext = Path.GetExtension(name) is { Length: > 1 } e ? e : ".txt";
        var p = new Microsoft.Windows.Storage.Pickers.FileSavePicker(on.AppWindow.Id)
        {
            SuggestedFileName = Path.GetFileNameWithoutExtension(name),
            DefaultFileExtension = ext,
        };
        p.FileTypeChoices.Add(ext[1..].ToUpperInvariant(), new List<string> { ext });
        return (await p.PickSaveFileAsync())?.Path;
    }

    public static async Task<string?> Open(Window on)
    {
        var p = new Microsoft.Windows.Storage.Pickers.FileOpenPicker(on.AppWindow.Id);
        p.FileTypeFilter.Add("*");
        return (await p.PickSingleFileAsync())?.Path;
    }
}

/// 짧은 질문. 단추 하나를 고르면 닫힌다. 닫기 단추와 Esc는 -1이다.
public static class Ask
{
    public static void Show(string title, IEnumerable<string> body, IReadOnlyList<(string Label, string Detail, bool Destructive)> buttons,
        Action<int, string> done, string? prompt = null, bool activate = true)
    {
        var width = Tokens.Get("prompt.width");
        var answered = false;
        PlainWindow? w = null;
        TextBox? field = prompt is null ? null : new TextBox();
        void Answer(int i)
        {
            if (answered) return;
            answered = true;
            w?.Discard();
            done(i, field?.Text ?? "");
        }
        var gap = Tokens.Get("space.2");
        var col = Ui.Column(gap, Ui.Text(title, "title", bold: true));
        col.Padding = new Thickness(Tokens.Get("space.6"));
        foreach (var b in body.Where(b => b.Length > 0)) col.Children.Add(Ui.Text(b));
        if (field is not null) col.Children.Add(field);
        for (var i = 0; i < buttons.Count; i++)
        {
            var n = i;
            var (label, detail, destructive) = buttons[i];
            var b = Ui.Button(label, () => Answer(n), destructive);
            b.HorizontalAlignment = HorizontalAlignment.Stretch;
            col.Children.Add(b);
            if (detail.Length > 0) col.Children.Add(Ui.Text(detail, "caption", 0.7));
        }
        col.KeyDown += (_, e) => { if (e.Key == Windows.System.VirtualKey.Escape) Answer(-1); };
        col.Width = width;
        col.Measure(new(width, double.PositiveInfinity));
        w = new PlainWindow(width, Math.Max(col.DesiredSize.Height, 120) + 48, () => Answer(-1)) { Title = title };
        Ui.SetContent(w, new ScrollViewer { Content = col });
        w.Reveal(activate);
    }
}
