// 주석 편집기 (FR-CAP-030–038). 문서는 코어가 가지고, 여기서는 그리기 명령을 그리고 입력을 돌려준다.
using System.Text.Json;
using Microsoft.UI.Dispatching;
using Microsoft.UI.Text;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Automation;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Input;
using Microsoft.UI.Xaml.Media;
using Microsoft.UI.Xaml.Shapes;
using Windows.System;
using DispatcherQueue = Microsoft.UI.Dispatching.DispatcherQueue;
using DispatcherQueueTimer = Microsoft.UI.Dispatching.DispatcherQueueTimer;
using DispatcherQueuePriority = Microsoft.UI.Dispatching.DispatcherQueuePriority;
using Point = Windows.Foundation.Point;

namespace XShell;

internal sealed class CaptureEditor(CoreBridge bridge)
{
    private PlainWindow? window;
    private readonly MarkupCanvas canvas = new();
    private readonly ScrollViewer scroll = new()
    {
        ZoomMode = ZoomMode.Enabled, MinZoomFactor = 0.05f, MaxZoomFactor = 16, HorizontalScrollMode = ScrollMode.Auto, VerticalScrollMode = ScrollMode.Auto,
        HorizontalScrollBarVisibility = ScrollBarVisibility.Auto, VerticalScrollBarVisibility = ScrollBarVisibility.Auto, IsTabStop = false,
    };
    private readonly StackPanel tools = Ui.Row(2), actions = Ui.Row(2), style = Ui.Row(2);
    private readonly TextBlock status = Ui.Text("", "caption", 0.65, wrap: false), zoom = Ui.Text("", "caption", 0.65, wrap: false);
    private readonly TextBlock suggestion = Ui.Text("", "caption", 0.65, wrap: false);
    private readonly Slider width = new() { MinWidth = 110, StepFrequency = 0.5, VerticalAlignment = VerticalAlignment.Center };
    private Button? acceptAll;
    private DispatcherQueueTimer? settle;
    private MarkupVm vm = new();
    private string shape = "";
    private bool applying;

    private void Send(string intent, params (string Key, object? Value)[] extra)
    {
        var d = new Dictionary<string, object?> { ["intent"] = intent };
        foreach (var (k, v) in extra) d[k] = v;
        bridge.Capture("editor", d);
    }

    public void Apply(MarkupVm next)
    {
        vm = next;
        if (!vm.Visible)
        {
            window?.Conceal();
            canvas.Clear();
            shape = "";
            return;
        }
        window ??= Create();
        window.Title = vm.Title;
        canvas.Apply(vm);
        Rebuild();
        status.Text = vm.Status;
        suggestion.Text = vm.SuggestionLabel ?? "";
        acceptAll!.Content = vm.AcceptAll;
        acceptAll.Visibility = vm.Suggestions.Length > 0 ? Visibility.Visible : Visibility.Collapsed;
        if (window.Shown) return;
        window.Reveal();
        // 창의 크기가 정해진 뒤에 맞춘다.
        window.DispatcherQueue.TryEnqueue(DispatcherQueuePriority.Low, () =>
        {
            Fit();
            canvas.TakeFocus();
        });
    }

    private PlainWindow Create()
    {
        canvas.Send = Send;
        canvas.HorizontalAlignment = HorizontalAlignment.Center;
        canvas.VerticalAlignment = VerticalAlignment.Center;
        scroll.Content = canvas;
        scroll.Background = Ui.Tint(0.05);
        scroll.ViewChanged += (_, _) => Zoomed();
        acceptAll = Ui.Button("", () => Send("accept_all"));
        width.ValueChanged += (_, _) =>
        {
            if (applying) return;
            // 끄는 동안 매번 보내지 않는다. 멈추면 한 번 보낸다.
            settle ??= Settle();
            settle.Stop();
            settle.Start();
        };
        var pad = new Thickness(Tokens.Get("space.2"), 0, Tokens.Get("space.2"), 0);
        var root = new Grid { RowSpacing = Tokens.Get("space.1"), Padding = new Thickness(0, Tokens.Get("space.1"), 0, Tokens.Get("space.1")) };
        var left = Ui.Row(Tokens.Get("space.3"), status, zoom);
        var right = Ui.Row(Tokens.Get("space.2"), suggestion, acceptAll);
        FrameworkElement[] rows = [Ui.Split(Strip(tools), actions), Strip(style), scroll, Ui.Split(left, right)];
        for (var i = 0; i < rows.Length; i++)
        {
            root.RowDefinitions.Add(new() { Height = i == 2 ? new GridLength(1, GridUnitType.Star) : GridLength.Auto });
            Grid.SetRow(rows[i], i);
            if (i != 2) rows[i].Margin = pad;
            root.Children.Add(rows[i]);
        }
        root.PreviewKeyDown += (_, e) =>
        {
            if (Native.Modifiers().Contains("ctrl") && Command(Keys.Name((int)e.Key))) e.Handled = true;
        };
        var w = new PlainWindow(Tokens.Get("capture.editor.width"), Tokens.Get("capture.editor.height"), () =>
        {
            canvas.Commit();
            Send("close");
        });
        Ui.SetContent(w, root);
        return w;
    }

    /// 창이 좁으면 옆으로 민다.
    private static ScrollViewer Strip(StackPanel row) => new()
    {
        Content = row, HorizontalScrollMode = ScrollMode.Auto, HorizontalScrollBarVisibility = ScrollBarVisibility.Auto,
        VerticalScrollMode = ScrollMode.Disabled, VerticalScrollBarVisibility = ScrollBarVisibility.Disabled,
    };

    private DispatcherQueueTimer Settle()
    {
        var t = window!.DispatcherQueue.CreateTimer();
        t.Interval = TimeSpan.FromMilliseconds(150);
        t.IsRepeating = false;
        t.Tick += (_, _) => { if (width.Value != vm.Width) Send("width", ("value", width.Value)); };
        return t;
    }

    /// 버튼 구성이 바뀔 때만 다시 만든다. 끄는 동안 매번 만들지 않는다.
    private void Rebuild()
    {
        applying = true;
        if (vm.WidthRange.Length == 2) (width.Minimum, width.Maximum) = (vm.WidthRange[0], vm.WidthRange[1]);
        if (settle is not { IsRunning: true }) width.Value = vm.Width;
        applying = false;
        AutomationProperties.SetName(width, vm.WidthLabel);
        ToolTipService.SetToolTip(width, vm.WidthLabel);
        var now = string.Join('|', vm.Tools.Concat(vm.Options).Concat(vm.Actions).Select(b => $"{b.Id},{b.On},{b.Disabled},{b.Label}"))
            + $"/{string.Join(',', vm.Colors.Select(c => System.Convert.ToHexString(c)))}/{System.Convert.ToHexString(vm.Color)}/{vm.Font}/{vm.Fonts.Length}";
        if (now == shape) return;
        shape = now;
        Fill(tools, vm.Tools.Select(b => CaptureUi.Button(b, id => Pick("tool", id))));
        Fill(actions, vm.Actions.Select(b => CaptureUi.Button(b, id => Pick("action", id))));
        List<UIElement> row = [.. vm.Colors.Select(Swatch), Custom(), width];
        // 빈 이름은 시스템 글꼴이다.
        if (vm.Fonts.Length > 0) row.Add(Ui.Choice(vm.Font, vm.Fonts.Select(f => (f, f.Length > 0 ? f : MarkupCanvas.SystemFont)), vm.Font, f => Send("font", ("name", f))));
        row.AddRange(vm.Options.Select(b => CaptureUi.Button(b, id => Pick("option", id))));
        Fill(style, row);
    }

    private static void Fill(StackPanel p, IEnumerable<UIElement> items)
    {
        p.Children.Clear();
        foreach (var i in items) p.Children.Add(i);
    }

    private static int[] Numbers(byte[] c) => [.. c.Select(v => (int)v)];

    private Button Swatch(byte[] c)
    {
        var side = Tokens.Get("capture.swatch");
        var on = c.SequenceEqual(vm.Color);
        var b = new Button
        {
            Width = side + 6, Height = side + 6, Padding = new Thickness(0), Background = Ui.Tint(0), VerticalAlignment = VerticalAlignment.Center,
            BorderBrush = on ? Ui.AccentTint(1) : Ui.Tint(0), BorderThickness = new Thickness(2), CornerRadius = new CornerRadius((side + 6) / 2),
            Content = new Ellipse { Width = side - 4, Height = side - 4, Fill = new SolidColorBrush(CaptureUi.Color(c)), Stroke = Ui.Tint(0.25), StrokeThickness = 1 },
        };
        var name = $"#{System.Convert.ToHexString(c.AsSpan(0, Math.Min(c.Length, 3)))}";
        AutomationProperties.SetName(b, name);
        ToolTipService.SetToolTip(b, name);
        b.Click += (_, _) => Send("color", ("color", Numbers(c)));
        return b;
    }

    /// 다른 색. 고르기를 마치고 닫을 때 한 번 보낸다.
    private DropDownButton Custom()
    {
        var start = CaptureUi.Color(vm.Color);
        var picker = new ColorPicker { Color = start, IsAlphaEnabled = true, IsMoreButtonVisible = true };
        var fly = new Flyout { Content = picker };
        fly.Closed += (_, _) => { if (picker.Color != start) Send("color", ("color", Numbers(CaptureUi.Rgba(picker.Color)))); };
        var side = Tokens.Get("capture.swatch") - 4;
        var b = new DropDownButton
        {
            Content = new Border { Width = side, Height = side, CornerRadius = new CornerRadius(Tokens.Get("radius.small")), Background = new SolidColorBrush(start) },
            Flyout = fly, VerticalAlignment = VerticalAlignment.Center,
        };
        AutomationProperties.SetName(b, $"#{System.Convert.ToHexString(vm.Color)}");
        return b;
    }

    private void Pick(string intent, string id)
    {
        canvas.Commit();
        Send(intent, ("id", id));
        canvas.TakeFocus();
    }

    private bool Command(string k)
    {
        switch (k)
        {
            case "=": Zoom(scroll.ZoomFactor * 1.25); return true;
            case "-": Zoom(scroll.ZoomFactor / 1.25); return true;
            case "0": Fit(); return true;
            // 글자를 치는 중이면 복사와 되돌리기는 글자 칸이 한다.
            case "c" or "z" when canvas.Typing: return false;
            case "z" or "d" or "[" or "]" or "c" or "s" or "w":
                canvas.Commit();
                Send("key", ("key", k), ("shift", Native.Modifiers().Contains("shift")), ("command", true));
                return true;
            default: return false;
        }
    }

    // ── 배율 ──

    private double Screen => scroll.XamlRoot?.RasterizationScale ?? 1;

    private void Zoom(double z) => scroll.ChangeView(null, null, (float)Math.Clamp(z, scroll.MinZoomFactor, scroll.MaxZoomFactor), true);

    private void Fit()
    {
        if (vm.Crop.W <= 0 || vm.Crop.H <= 0 || scroll.ViewportWidth <= 0) return;
        // 처음에는 화면에서 본 크기를 넘지 않게 맞춘다.
        Zoom(Math.Min(Math.Min(scroll.ViewportWidth / vm.Crop.W, scroll.ViewportHeight / vm.Crop.H), 1 / Screen));
    }

    private void Zoomed()
    {
        zoom.Text = $"{scroll.ZoomFactor * Screen * 100:0}%";
        canvas.Zoom = scroll.ZoomFactor;
    }
}

/// 1 DIP = 원본 1픽셀. 배율은 스크롤 뷰가 맡는다.
internal sealed class MarkupCanvas : UserControl
{
    public const string SystemFont = "Segoe UI";
    public delegate void Sender(string intent, params (string Key, object? Value)[] extra);

    /// 자른 자리만 보이는 판. 안쪽 좌표는 원본 이미지의 픽셀이다.
    private readonly Canvas board = new() { Background = new SolidColorBrush(Windows.UI.Color.FromArgb(0, 0, 0, 0)) };
    private readonly Canvas art = new(), prims = new(), marks = new() { IsHitTestVisible = false };
    private readonly Image picture = new() { Stretch = Stretch.Fill };
    private readonly FrameSlot slot = new();
    /// 도형의 원문 → 만들어 둔 요소. 바뀐 것만 새로 만든다.
    private Dictionary<string, Queue<UIElement>> made = [];
    /// 곱하기로 칠하는 형광펜이 바탕을 읽는 사본. 처음 쓸 때 만든다.
    private System.Drawing.Bitmap? under;
    private MarkupVm vm = new();
    private TextBox? input;
    private ulong token;
    private bool pressed;
    private double zoom = 1;
    private ClickCounter clicks;

    public Sender Send { get; set; } = (_, _) => { };
    public bool Typing => input is not null;

    public double Zoom
    {
        set
        {
            if (value <= 0 || value == zoom) return;
            zoom = value;
            Marks();
        }
    }

    public MarkupCanvas()
    {
        IsTabStop = true;
        UseSystemFocusVisuals = false;
        prims.IsHitTestVisible = picture.IsHitTestVisible = false;
        foreach (var c in (UIElement[])[picture, prims, marks]) art.Children.Add(c);
        board.Children.Add(art);
        Content = board;
        board.PointerPressed += Down;
        board.PointerMoved += (_, e) => { if (pressed) At("drag", e); };
        board.PointerReleased += (_, e) => board.ReleasePointerCapture(e.Pointer);
        board.PointerCaptureLost += (_, _) => { if (pressed) { pressed = false; Send("up"); } };
        // 화살표로 스크롤하기 전에 먼저 본다.
        PreviewKeyDown += Key;
    }

    public void TakeFocus() { if (input is null) Focus(FocusState.Programmatic); }

    public void Clear()
    {
        Drop();
        vm = new();
        slot.Set(null);
        picture.Source = null;
        prims.Children.Clear();
        marks.Children.Clear();
        made = [];
        under?.Dispose();
        under = null;
    }

    public void Apply(MarkupVm next)
    {
        vm = next;
        if (slot.Set(vm.Image))
        {
            picture.Source = slot.Image;
            (picture.Width, picture.Height) = (vm.Image.W, vm.Image.H);
            under?.Dispose();
            under = null;
            made = [];
        }
        (board.Width, board.Height) = (Math.Max(vm.Crop.W, 0), Math.Max(vm.Crop.H, 0));
        board.Clip = new RectangleGeometry { Rect = new(0, 0, board.Width, board.Height) };
        art.RenderTransform = new TranslateTransform { X = -vm.Crop.X, Y = -vm.Crop.Y };
        AutomationProperties.SetName(this, vm.Title);
        AutomationProperties.SetHelpText(this, vm.Status);
        Prims();
        Marks();
        SyncInput();
    }

    // ── 도형 ──

    private void Prims()
    {
        var next = new List<UIElement>();
        var kept = new Dictionary<string, Queue<UIElement>>();
        foreach (var p in vm.Prims)
        {
            var key = p.GetRawText();
            var e = made.TryGetValue(key, out var q) && q.Count > 0 ? q.Dequeue() : Element(Vm.Parse<PrimVm>(key));
            if (e is null) continue;
            if (!kept.TryGetValue(key, out var k)) kept[key] = k = new();
            k.Enqueue(e);
            next.Add(e);
        }
        made = kept;
        // 앞에서부터 같은 것은 그대로 둔다.
        var same = 0;
        while (same < next.Count && same < prims.Children.Count && ReferenceEquals(prims.Children[same], next[same])) same++;
        while (prims.Children.Count > same) prims.Children.RemoveAt(prims.Children.Count - 1);
        foreach (var e in next.Skip(same)) prims.Children.Add(e);
    }

    private static SolidColorBrush? Fill(byte[]? c) => c is null ? null : new(CaptureUi.Color(c));

    private UIElement? Element(PrimVm p)
    {
        switch (p.Op)
        {
            case "path":
                if (p.Multiply && Multiply(p) is { } patch) return patch;
                return new Microsoft.UI.Xaml.Shapes.Path
                {
                    Data = Geometry(p.Cmds), Fill = Fill(p.Fill), Stroke = Fill(p.Stroke), StrokeThickness = p.Width,
                    StrokeLineJoin = PenLineJoin.Round, StrokeStartLineCap = PenLineCap.Round, StrokeEndLineCap = PenLineCap.Round,
                };
            case "text":
                return Place(new TextBlock
                {
                    Text = p.Text, FontFamily = new FontFamily(p.Font.Length > 0 ? p.Font : SystemFont), FontSize = Math.Max(p.Size, 1),
                    FontWeight = p.Bold ? FontWeights.Bold : FontWeights.Normal, Foreground = Fill(p.Color),
                }, p.X, p.Y);
            case "patch":
                using (var src = Frames.Bitmap(p.Image))
                {
                    if (src is null) return null;
                    // 모자이크는 칸의 경계가 뚜렷해야 하므로 여기서 늘려 둔다.
                    int w = Math.Max((int)Math.Round(p.Rect.W), 1), h = Math.Max((int)Math.Round(p.Rect.H), 1);
                    using var big = LayeredWindow.Canvas(w, h);
                    using (var g = System.Drawing.Graphics.FromImage(big))
                    {
                        g.InterpolationMode = System.Drawing.Drawing2D.InterpolationMode.NearestNeighbor;
                        g.PixelOffsetMode = System.Drawing.Drawing2D.PixelOffsetMode.Half;
                        g.DrawImage(src, new System.Drawing.Rectangle(0, 0, w, h));
                    }
                    return Place(new Image { Source = Frames.Source(big), Width = p.Rect.W, Height = p.Rect.H, Stretch = Stretch.Fill }, p.Rect.X, p.Rect.Y);
                }
            default: return null;
        }
    }

    private static T Place<T>(T e, double x, double y) where T : UIElement
    {
        Canvas.SetLeft(e, x);
        Canvas.SetTop(e, y);
        return e;
    }

    /// 그리기 명령을 하나씩 푼다: 이름과 좌표.
    private static IEnumerable<(char Op, double[] At)> Steps(JsonElement[] cmds)
    {
        foreach (var c in cmds)
        {
            if (c.ValueKind == JsonValueKind.String) { yield return ('Z', []); continue; }
            foreach (var k in c.EnumerateObject()) yield return (k.Name[0], [.. k.Value.EnumerateArray().Select(v => v.GetDouble())]);
        }
    }

    private static PathGeometry Geometry(JsonElement[] cmds)
    {
        var g = new PathGeometry { FillRule = FillRule.Nonzero };
        PathFigure? f = null;
        foreach (var (op, a) in Steps(cmds))
            switch (op)
            {
                case 'M': g.Figures.Add(f = new PathFigure { StartPoint = new Point(a[0], a[1]) }); break;
                case 'L': f?.Segments.Add(new LineSegment { Point = new Point(a[0], a[1]) }); break;
                case 'C': f?.Segments.Add(new BezierSegment { Point1 = new Point(a[0], a[1]), Point2 = new Point(a[2], a[3]), Point3 = new Point(a[4], a[5]) }); break;
                case 'Z': if (f is not null) f.IsClosed = true; break;
            }
        return g;
    }

    /// 형광펜: XAML에는 곱하기 합성이 없어 바탕 이미지와 곱한 조각을 만든다.
    /// 아래에 다른 도형이 있으면 그 색은 섞이지 않는다. 내보낸 그림은 코어가 따로 그린다.
    private Image? Multiply(PrimVm p)
    {
        under ??= Frames.Bitmap(vm.Image);
        if (under is null) return null;
        using var path = new System.Drawing.Drawing2D.GraphicsPath(System.Drawing.Drawing2D.FillMode.Winding);
        System.Drawing.PointF at = default;
        foreach (var (op, a) in Steps(p.Cmds))
        {
            System.Drawing.PointF P(int i) => new((float)a[i], (float)a[i + 1]);
            switch (op)
            {
                case 'M': path.StartFigure(); at = P(0); break;
                case 'L': path.AddLine(at, P(0)); at = P(0); break;
                case 'C': path.AddBezier(at, P(0), P(2), P(4)); at = P(4); break;
                case 'Z': path.CloseFigure(); break;
            }
        }
        var line = (float)Math.Max(p.Width, 0);
        var box = path.GetBounds();
        box.Inflate(line / 2 + 2, line / 2 + 2);
        var r = System.Drawing.Rectangle.Intersect(System.Drawing.Rectangle.Ceiling(box), new(0, 0, under.Width, under.Height));
        if (r.Width <= 0 || r.Height <= 0) return null;
        using var ink = LayeredWindow.Canvas(r.Width, r.Height);
        using (var g = System.Drawing.Graphics.FromImage(ink))
        {
            g.SmoothingMode = System.Drawing.Drawing2D.SmoothingMode.AntiAlias;
            g.TranslateTransform(-r.X, -r.Y);
            if (p.Fill is { } f)
            {
                using var brush = new System.Drawing.SolidBrush(Paint.Of(CaptureUi.Color(f)));
                g.FillPath(brush, path);
            }
            if (p.Stroke is { } s)
            {
                using var pen = new System.Drawing.Pen(Paint.Of(CaptureUi.Color(s)), line)
                {
                    LineJoin = System.Drawing.Drawing2D.LineJoin.Round, StartCap = System.Drawing.Drawing2D.LineCap.Round, EndCap = System.Drawing.Drawing2D.LineCap.Round,
                };
                g.DrawPath(pen, path);
            }
        }
        byte[] top = Pixels(ink, new(0, 0, r.Width, r.Height)), bottom = Pixels(under, r);
        // 둘 다 곱한 값이라 색은 그대로 곱하고 투명도는 칠한 만큼이다.
        for (var i = 0; i < top.Length; i++)
            if (i % 4 != 3) top[i] = (byte)((top[i] * bottom[i] + 127) / 255);
        return Place(new Image { Source = Frames.Source(top, r.Width, r.Height), Width = r.Width, Height = r.Height, Stretch = Stretch.Fill }, r.X, r.Y);
    }

    private static byte[] Pixels(System.Drawing.Bitmap b, System.Drawing.Rectangle r)
    {
        var d = b.LockBits(r, System.Drawing.Imaging.ImageLockMode.ReadOnly, System.Drawing.Imaging.PixelFormat.Format32bppPArgb);
        var all = new byte[r.Width * r.Height * 4];
        // 일부만 잠그면 줄 간격은 그림 전체의 것이다.
        for (var y = 0; y < r.Height; y++) System.Runtime.InteropServices.Marshal.Copy(d.Scan0 + y * d.Stride, all, y * r.Width * 4, r.Width * 4);
        b.UnlockBits(d);
        return all;
    }

    // ── 선택, 제안, 자르기 표시. 배율과 무관하게 같은 굵기로 보인다. ──

    private void Marks()
    {
        marks.Children.Clear();
        var px = 1 / zoom;
        if (vm.Selection is { } sel) Box(sel, Ui.AccentTint(1), px, false);
        foreach (var s in vm.Suggestions) Box(s.Rect, Tokens.Brush("color.status.warning"), 2 * px, true);
        if (vm.CropDraft is { } c)
        {
            var g = new GeometryGroup { FillRule = FillRule.EvenOdd };
            g.Children.Add(new RectangleGeometry { Rect = new(vm.Crop.X, vm.Crop.Y, Math.Max(vm.Crop.W, 0), Math.Max(vm.Crop.H, 0)) });
            g.Children.Add(new RectangleGeometry { Rect = new(c.X, c.Y, Math.Max(c.W, 0), Math.Max(c.H, 0)) });
            marks.Children.Add(new Microsoft.UI.Xaml.Shapes.Path { Data = g, Fill = Tokens.Brush("color.overlay.dim") });
            Box(c, new SolidColorBrush(Windows.UI.Color.FromArgb(255, 255, 255, 255)), px, false);
        }
        var h = Tokens.Get("capture.handle") * px;
        foreach (var q in vm.Handles.Where(q => q.Length == 2))
            marks.Children.Add(Place(new Ellipse
            {
                Width = h, Height = h, StrokeThickness = px, Stroke = Ui.AccentTint(1), Fill = new SolidColorBrush(Windows.UI.Color.FromArgb(255, 255, 255, 255)),
            }, q[0] - h / 2, q[1] - h / 2));
    }

    private void Box(AreaVm r, Brush line, double width, bool dash)
    {
        var b = new Rectangle { Width = Math.Max(r.W, 0), Height = Math.Max(r.H, 0), Stroke = line, StrokeThickness = width };
        if (dash) b.StrokeDashArray = [4, 3];
        marks.Children.Add(Place(b, r.X, r.Y));
    }

    // ── 글자 입력. 한글 조합을 위해 글자 칸을 쓴다. ──

    private void Drop()
    {
        if (input is { } t) art.Children.Remove(t);
        input = null;
    }

    private void SyncInput()
    {
        if (vm.TextInput is not { } t)
        {
            if (input is null) return;
            Drop();
            TakeFocus();
            return;
        }
        if (input is null || token != t.Token)
        {
            Drop();
            token = t.Token;
            var clear = new SolidColorBrush(Windows.UI.Color.FromArgb(0, 0, 0, 0));
            var n = new TextBox
            {
                AcceptsReturn = true, TextWrapping = TextWrapping.NoWrap, Text = t.Text, Padding = new Thickness(0), BorderThickness = new Thickness(0),
                MinHeight = 0, IsSpellCheckEnabled = false, Background = clear,
            };
            foreach (var k in (string[])["TextControlBackground", "TextControlBackgroundPointerOver", "TextControlBackgroundFocused"]) n.Resources[k] = clear;
            foreach (var k in (string[])["TextControlBorderThemeThickness", "TextControlBorderThemeThicknessFocused"]) n.Resources[k] = new Thickness(0);
            n.Loaded += (_, _) =>
            {
                n.Focus(FocusState.Programmatic);
                n.SelectAll();
            };
            input = n;
            art.Children.Add(n);
        }
        input.FontFamily = new FontFamily(t.Font.Length > 0 ? t.Font : SystemFont);
        input.FontSize = Math.Max(t.Size, 1);
        input.FontWeight = t.Bold ? FontWeights.Bold : FontWeights.Normal;
        input.MinWidth = t.Size;
        var ink = new SolidColorBrush(CaptureUi.Color(t.Color));
        input.Foreground = ink;
        foreach (var k in (string[])["TextControlForegroundPointerOver", "TextControlForegroundFocused"]) input.Resources[k] = ink;
        Place(input, t.X, t.Y);
    }

    public void Commit()
    {
        if (input is not { } t) return;
        // 글자 칸의 줄바꿈은 CR이다.
        var text = t.Text.Replace("\r\n", "\n").Replace('\r', '\n');
        Drop();
        Send("text", ("token", token), ("text", text));
    }

    // ── 입력 ──

    private void At(string intent, PointerRoutedEventArgs e, params (string Key, object? Value)[] extra)
    {
        var p = e.GetCurrentPoint(art).Position;
        Send(intent, [("x", p.X), ("y", p.Y), ("shift", Native.Modifiers().Contains("shift")), .. extra]);
    }

    private void Down(object s, PointerRoutedEventArgs e)
    {
        // 글자 칸 안을 누른 것은 글자 칸이 처리한다.
        if (e.Handled || !e.GetCurrentPoint(board).Properties.IsLeftButtonPressed) return;
        Commit();
        Focus(FocusState.Pointer);
        e.Handled = true;
        var p = e.GetCurrentPoint(art).Position;
        if (vm.Suggestions.FirstOrDefault(x => x.Rect.Contains(p.X, p.Y)) is { } hit)
        {
            Send("accept_suggestion", ("id", hit.Id));
            return;
        }
        pressed = board.CapturePointer(e.Pointer);
        At("down", e, ("clicks", clicks.Press(p.X * zoom, p.Y * zoom)), ("zoom", zoom));
        if (!pressed) Send("up");
    }

    private void Key(object s, KeyRoutedEventArgs e)
    {
        var mods = Native.Modifiers();
        if (input is not null)
        {
            // Esc와 Ctrl+Enter는 확정, Enter는 줄바꿈이다.
            if (e.Key != VirtualKey.Escape && !(e.Key == VirtualKey.Enter && mods.Contains("ctrl"))) return;
            Commit();
            TakeFocus();
            e.Handled = true;
            return;
        }
        var name = Keys.Name((int)e.Key);
        if (name.Length == 0 || mods.Contains("ctrl") || mods.Contains("alt")) return;
        Send("key", ("key", name), ("shift", mods.Contains("shift")), ("command", false));
        e.Handled = true;
    }
}
