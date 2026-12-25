// 영역 선택 오버레이 (specs/08 §7)와 지연 캡처의 남은 시간. 판정은 모두 코어의 선택 모델이 하고, 여기서는 입력을 넘기고 상태를 그린다.
using System.Drawing;
using System.Drawing.Drawing2D;
using System.Drawing.Imaging;
using System.Drawing.Text;
using System.Text.Json;
using Microsoft.UI.Xaml;

namespace XShell;

internal sealed class CaptureOverlay(CoreBridge bridge)
{
    private ulong? session;
    private CaptureSelection? selection;
    private CaptureOverlayVm vm = new();
    private readonly List<OverlaySurface> surfaces = [];
    private CaptureBar? bar;
    private string barKey = "";

    public void Apply(CaptureOverlayVm next)
    {
        if (!next.Visible)
        {
            if (next.Session == session) Close();
            return;
        }
        if (next.Session == session && selection is not null)
        {
            Input(s => s.SetMode(next.Init));
            return;
        }
        Close();
        if (CaptureSelection.Create(next.Init) is not { } made)
        {
            bridge.Capture("overlay", new() { ["session"] = next.Session, ["outcome"] = new Dictionary<string, object?> { ["outcome"] = "cancel" } });
            return;
        }
        (session, selection, vm) = (next.Session, made, next);
        foreach (var d in next.Displays) surfaces.Add(new OverlaySurface(this, d, next.Freeze ? d.Image : null, next.Hint ?? ""));
        Input(s => s.State());
        Native.GetCursorPos(out var p);
        var first = surfaces.FirstOrDefault(s => s.Bounds.Contains(p.X, p.Y)) ?? surfaces.FirstOrDefault();
        foreach (var s in surfaces) s.Reveal();
        if (first is not null) Native.SetForegroundWindow(first.Hwnd);
    }

    /// 물리 좌표를 그 자리 디스플레이의 배율로 바꾼다. 끌면서 다른 화면으로 나가도 이어진다.
    public (double X, double Y) ToLogical(int x, int y)
    {
        var s = surfaces.FirstOrDefault(o => o.Bounds.Contains(x, y)) ?? surfaces[0];
        return (s.Frame.X + (x - s.Bounds.X) / s.Scale, s.Frame.Y + (y - s.Bounds.Y) / s.Scale);
    }

    public void Input(Func<CaptureSelection, string> act)
    {
        if (selection is null) return;
        var st = Vm.Parse<SelectState>(act(selection));
        foreach (var s in surfaces) s.Show(st);
        Toolbar(st);
        if (st.CopyColor is { } c) bridge.Capture("overlay", new() { ["copy_color"] = c });
        // 결과는 뜯어보지 않고 그대로 돌려준다.
        if (st.Outcome is { ValueKind: JsonValueKind.Object } o) bridge.Capture("overlay", new() { ["session"] = session, ["outcome"] = o });
    }

    /// 버튼을 눌러도 오버레이의 초점은 그대로라 글쇠가 계속 듣는다.
    private void Toolbar(SelectState st)
    {
        if (!st.Toolbar || st.ToolbarAt.Length != 2 || surfaces.Count == 0)
        {
            bar?.Dismiss();
            return;
        }
        double x = st.ToolbarAt[0], y = st.ToolbarAt[1];
        var on = surfaces.FirstOrDefault(s => x >= s.Frame.X && x < s.Frame.Right && y >= s.Frame.Y - 1 && y <= s.Frame.Bottom + 1) ?? surfaces[0];
        bar ??= new CaptureBar(activates: false);
        var key = $"{session}/{st.Ratio}/{x}/{y}";
        if (bar.Shown && key == barKey) return;
        barKey = key;
        List<UIElement?> items = [.. vm.Toolbar.Select(b => CaptureUi.Button(b, id => Input(s => s.Action(id))))];
        if (vm.Ratios.Length > 1)
            items.Add(Ui.Menu(vm.Ratios[Math.Clamp(st.Ratio, 0, vm.Ratios.Length - 1)], vm.Ratios[Math.Clamp(st.Ratio, 0, vm.Ratios.Length - 1)],
                vm.Ratios.Select((r, i) => (r, true, i == st.Ratio, (Action)(() => Input(s => s.SetRatio(i)))))));
        bar.ShowAtPoint(on.Bounds.X + (x - on.Frame.X) * on.Scale, on.Bounds.Y + (y - on.Frame.Y) * on.Scale, on.Bounds, on.Scale, items);
    }

    private void Close()
    {
        bar?.Dismiss();
        foreach (var s in surfaces) s.Dispose();
        surfaces.Clear();
        selection?.Dispose();
        selection = null;
        session = null;
    }
}

/// 디스플레이 하나를 덮는 창. 바뀐 자리만 다시 그린다.
internal sealed class OverlaySurface : NativeWindow
{
    /// 그릴 것 하나: 차지하는 자리와 그리기.
    private readonly record struct Mark(RectangleF Box, Action<Graphics> Draw);

    private readonly CaptureOverlay owner;
    private readonly string hint;
    private readonly nint dc, dib, old;
    private readonly Bitmap surface;
    /// 멈춘 화면. 없으면 아래가 비친다.
    private readonly Bitmap? plain;
    private readonly Font font;
    private readonly nint cross = Native.LoadCursorW(0, 32515);
    private List<Mark> marks = [];
    private RectangleF hole;
    private bool dimmed, drawn, shown;
    private ClickCounter clicks;

    public Rectangle Bounds { get; }
    public AreaVm Frame { get; }
    public double Scale { get; }

    public OverlaySurface(CaptureOverlay owner, OverlayDisplayVm d, FrameRef? frozen, string hint)
        : base(Native.WS_EX_LAYERED | Native.WS_EX_TOOLWINDOW | Native.WS_EX_TOPMOST)
    {
        (this.owner, this.hint, Frame) = (owner, hint, d.Frame);
        Bounds = Native.ToPhysical(d.Frame);
        Scale = d.Frame.W > 0 ? Bounds.Width / d.Frame.W : 1;
        int w = Math.Max(Bounds.Width, 1), h = Math.Max(Bounds.Height, 1);
        var screen = Native.GetDC(0);
        dc = Native.CreateCompatibleDC(screen);
        Native.ReleaseDC(0, screen);
        // 음수 높이는 위에서 아래로 놓인 그림이다.
        var info = new Native.BITMAPINFOHEADER { Size = 40, Width = w, Height = -h, Planes = 1, BitCount = 32 };
        dib = Native.CreateDIBSection(dc, ref info, 0, out var bits, 0, 0);
        old = Native.SelectObject(dc, dib);
        surface = new Bitmap(w, h, w * 4, PixelFormat.Format32bppPArgb, bits);
        font = new Font("Consolas", (float)(Tokens.Get("type.mono.size") * Scale), GraphicsUnit.Pixel);
        if (Frames.Bitmap(frozen) is { } img)
        {
            // 물리 크기와 같으면 그대로, 아니면 한 번만 맞춰 둔다.
            if (img.Width == w && img.Height == h) plain = img;
            else
            {
                plain = LayeredWindow.Canvas(w, h);
                using (var g = Graphics.FromImage(plain)) g.DrawImage(img, new Rectangle(0, 0, w, h));
                img.Dispose();
            }
        }
        // 글자 입력기가 글쇠를 가로채지 않게 한다.
        Native.ImmAssociateContext(Hwnd, 0);
        Native.SetWindowTextW(Hwnd, hint);
    }

    public void Reveal()
    {
        Native.ShowWindow(Hwnd, Native.SW_SHOWNOACTIVATE);
        shown = true;
    }

    public override void Dispose()
    {
        if (shown) Native.ShowWindow(Hwnd, Native.SW_HIDE);
        base.Dispose();
        surface.Dispose();
        plain?.Dispose();
        font.Dispose();
        Native.SelectObject(dc, old);
        Native.DeleteObject(dib);
        Native.DeleteDC(dc);
    }

    // ── 입력 ──

    protected override nint? OnMessage(uint msg, nint w, nint l)
    {
        switch (msg)
        {
            case Native.WM_SETCURSOR: Native.SetCursor(cross); return 1;
            case Native.WM_MOUSEMOVE: Pointer(l, (s, x, y, shift, alt) => s.Move(x, y, shift, alt)); return 0;
            case Native.WM_LBUTTONDOWN or Native.WM_RBUTTONDOWN:
                var button = msg == Native.WM_RBUTTONDOWN ? 1u : 0u;
                var n = clicks.Press((short)l, (short)(l >> 16));
                if (button == 0) Native.SetCapture(Hwnd);
                Pointer(l, (s, x, y, shift, alt) => s.Down(x, y, button, n, shift, alt));
                return 0;
            case Native.WM_LBUTTONUP:
                Native.ReleaseCapture();
                Pointer(l, (s, x, y, shift, alt) => s.Up(x, y, shift, alt));
                return 0;
            case Native.WM_KEYDOWN or Native.WM_SYSKEYDOWN:
                var name = Keys.Name((int)w);
                if (name.Length == 0) return null;
                var m = Native.Modifiers();
                owner.Input(s => s.Key(name, m.Contains("shift"), m.Contains("alt"), m.Contains("ctrl")));
                return 0;
            default: return null;
        }
    }

    private void Pointer(nint l, Func<CaptureSelection, double, double, bool, bool, string> act)
    {
        var m = Native.Modifiers();
        var (x, y) = owner.ToLogical(Bounds.X + (short)l, Bounds.Y + (short)(l >> 16));
        owner.Input(s => act(s, x, y, m.Contains("shift"), m.Contains("alt")));
    }

    // ── 그리기 ──

    private PointF At(double x, double y) => new((float)((x - Frame.X) * Scale), (float)((y - Frame.Y) * Scale));

    private RectangleF At(AreaVm r)
    {
        var p = At(r.X, r.Y);
        return new(p.X, p.Y, (float)(r.W * Scale), (float)(r.H * Scale));
    }

    private float Px(double v) => (float)(v * Scale);

    public void Show(SelectState s)
    {
        var next = new List<Mark>();
        var dim = s.Mode is "area" or "window";
        var target = s.Rect ?? s.Highlight;
        var box = target is { } t ? At(t) : RectangleF.Empty;
        if (target is not null)
        {
            var brand = Paint.Of(Tokens.Color("color.brand"));
            var line = Px(s.Rect is null ? 2 : 1);
            var o = RectangleF.Inflate(box, line, line);
            foreach (var side in (RectangleF[])[new(o.X, o.Y, o.Width, line), new(o.X, box.Bottom, o.Width, line), new(o.X, o.Y, line, o.Height), new(box.Right, o.Y, line, o.Height)])
                next.Add(new(side, g => Fill(g, brand, side)));
            var size = Px(Tokens.Get("capture.handle"));
            foreach (var h in s.Handles.Where(h => h.Length == 2))
            {
                var c = At(h[0], h[1]);
                var dot = new RectangleF(c.X - size / 2, c.Y - size / 2, size, size);
                next.Add(new(RectangleF.Inflate(dot, 2, 2), g =>
                {
                    using var pen = new Pen(brand, Px(1));
                    g.FillEllipse(Brushes.White, dot);
                    g.DrawEllipse(pen, dot);
                }));
            }
            if (s.Size.Length > 0 && s.SizeAt.Length == 2 && box.IntersectsWith(Whole)) Tag(next, s.Size, At(s.SizeAt[0], s.SizeAt[1]));
        }
        if (s.Rect is null && s.Mode != "window" && s.Crosshair.Length == 2)
        {
            var p = At(s.Crosshair[0], s.Crosshair[1]);
            if (Whole.Contains(p))
            {
                // 밝은 줄과 어두운 줄을 나란히 그어 어떤 바탕에서도 보이게 한다.
                float x = MathF.Floor(p.X), y = MathF.Floor(p.Y);
                foreach (var (r, white) in ((RectangleF, bool)[])[(new(x, 0, 1, Whole.Height), true), (new(x + 1, 0, 1, Whole.Height), false),
                    (new(0, y, Whole.Width, 1), true), (new(0, y + 1, Whole.Width, 1), false)])
                    next.Add(new(r, g => Fill(g, Color.FromArgb(150, white ? Color.White : Color.Black), r)));
            }
        }
        if (s.Ruler is { } ruler) Ruler(next, ruler);
        if (s.Loupe is { } loupe) Loupe(next, loupe);
        if (hint.Length > 0 && s.Rect is null)
        {
            var z = Measure(hint);
            Tag(next, hint, new(Whole.Width / 2 - z.Width / 2, Whole.Height - Px(Tokens.Get("hud.bottom_offset"))));
        }
        Repaint(next, dim, box);
        Native.SetWindowTextW(Hwnd, string.Join(", ", new[] { hint, s.Size, s.Loupe?.Color ?? "", s.Ruler?.Label ?? "" }.Where(x => x.Length > 0)));
    }

    private RectangleF Whole => new(0, 0, Bounds.Width, Bounds.Height);

    private static void Fill(Graphics g, Color c, RectangleF r)
    {
        using var b = new SolidBrush(c);
        g.FillRectangle(b, r);
    }

    private void Repaint(List<Mark> next, bool dim, RectangleF box)
    {
        using var dirty = new Region();
        dirty.MakeEmpty();
        if (!drawn || dim != dimmed) dirty.Union(Whole);
        else
        {
            foreach (var m in marks.Concat(next)) dirty.Union(RectangleF.Inflate(m.Box, 1, 1));
            // 어두운 바탕에서 뚫린 자리가 달라진 만큼만.
            using var moved = new Region(RectangleF.Inflate(hole, 1, 1));
            moved.Xor(RectangleF.Inflate(box, 1, 1));
            if (dim && hole != box) dirty.Union(moved);
        }
        (marks, dimmed, hole, drawn) = (next, dim, box, true);
        dirty.Intersect(Whole);
        using var identity = new Matrix();
        var scans = dirty.GetRegionScans(identity);
        if (scans.Length == 0) return;
        Native.GdiFlush();
        using (var g = Graphics.FromImage(surface))
        {
            g.SetClip(dirty, CombineMode.Replace);
            g.CompositingMode = CompositingMode.SourceCopy;
            if (plain is null)
                // 완전히 투명한 곳은 클릭이 아래 창으로 넘어가므로 늘 조금은 칠한다.
                Fill(g, Color.FromArgb(1, 0, 0, 0), Whole);
            else
                foreach (var r in scans) g.DrawImage(plain, r, r, GraphicsUnit.Pixel);
            g.CompositingMode = CompositingMode.SourceOver;
            if (dim)
            {
                g.SetClip(box, CombineMode.Exclude);
                Fill(g, Paint.Of(Tokens.Color("color.overlay.dim")), Whole);
                g.SetClip(dirty, CombineMode.Replace);
            }
            g.SmoothingMode = SmoothingMode.AntiAlias;
            // 투명한 바탕에 그리는 글자라 ClearType을 쓰지 않는다.
            g.TextRenderingHint = TextRenderingHint.AntiAlias;
            foreach (var m in marks) m.Draw(g);
        }
        var pos = new Native.POINT { X = Bounds.X, Y = Bounds.Y };
        var size = new Native.SIZE { W = surface.Width, H = surface.Height };
        var zero = new Native.POINT();
        var blend = new Native.BLENDFUNCTION { Alpha = 255, Format = 1 };
        Native.UpdateLayeredWindow(Hwnd, 0, ref pos, ref size, dc, ref zero, 0, ref blend, 2);
    }

    private SizeF Measure(string t)
    {
        using var g = Graphics.FromHwnd(0);
        return g.MeasureString(t, font, PointF.Empty, StringFormat.GenericTypographic);
    }

    /// 어두운 바탕의 글자. 화면 밖으로 나가지 않게 민다.
    private RectangleF Tag(List<Mark> to, string text, PointF at, float indent = 0)
    {
        var z = Measure(text);
        float px = Px(Tokens.Get("space.2")), py = Px(Tokens.Get("space.1")), w = z.Width + px * 2 + indent, h = z.Height + py;
        var r = new RectangleF(Math.Clamp(at.X, 0, Math.Max(Whole.Width - w, 0)), Math.Clamp(at.Y, 0, Math.Max(Whole.Height - h, 0)), w, h);
        to.Add(new(r, g =>
        {
            using var back = new SolidBrush(Color.FromArgb(190, 0, 0, 0));
            using var path = TrayArt.Rounded(r, py);
            g.FillPath(back, path);
            g.DrawString(text, font, Brushes.White, new PointF(r.X + px + indent, r.Y + py / 2), StringFormat.GenericTypographic);
        }));
        return r;
    }

    private void Ruler(List<Mark> to, RulerVm r)
    {
        var red = Paint.Of(Tokens.Color("color.status.critical"));
        foreach (var g in r.Guides.Append([r.From, r.To]))
        {
            if (g.Length != 2 || g[0].Length != 2 || g[1].Length != 2) continue;
            PointF a = At(g[0][0], g[0][1]), b = At(g[1][0], g[1][1]);
            var line = RectangleF.FromLTRB(Math.Min(a.X, b.X), Math.Min(a.Y, b.Y), Math.Max(a.X, b.X), Math.Max(a.Y, b.Y));
            to.Add(new(RectangleF.Inflate(line, 2, 2), c =>
            {
                using var pen = new Pen(red, Math.Max(Px(1), 1));
                c.DrawLine(pen, a, b);
            }));
        }
        if (r.To.Length != 2) return;
        var p = At(r.To[0], r.To[1]);
        var gap = Px(Tokens.Get("space.3"));
        if (Whole.Contains(p) && r.Label.Length > 0) Tag(to, r.Label, new(p.X + gap, p.Y + gap));
    }

    private void Loupe(List<Mark> to, LoupeVm l)
    {
        var at = At(l.X, l.Y);
        var side = Px(l.Side * l.Zoom);
        var box = new RectangleF(at.X, at.Y, side, side);
        if (l.Side <= 0 || !Whole.IntersectsWith(box)) return;
        to.Add(new(RectangleF.Inflate(box, 2, 2), g =>
        {
            using var img = Frames.FromRgba(l.Pixels, l.Side, l.Side);
            using var path = TrayArt.Rounded(box, Px(Tokens.Get("radius.small")));
            var state = g.Save();
            g.SetClip(path, CombineMode.Intersect);
            g.FillRectangle(Brushes.Black, box);
            g.InterpolationMode = InterpolationMode.NearestNeighbor;
            g.PixelOffsetMode = PixelOffsetMode.Half;
            g.DrawImage(img, box, new RectangleF(0, 0, l.Side, l.Side), GraphicsUnit.Pixel);
            float z = side / l.Side, mid = l.Side / 2 * z;
            using var white = new Pen(Color.White, Px(1));
            g.DrawRectangle(white, box.X + mid, box.Y + mid, z, z);
            g.Restore(state);
            using var edge = new Pen(Color.FromArgb(204, 255, 255, 255), Px(1));
            g.DrawPath(edge, path);
        }));
        var first = Tag(to, l.Position, new(box.X, box.Bottom + Px(2)));
        var chip = first.Height * 0.55f;
        var second = Tag(to, l.Color, new(box.X, first.Bottom + Px(2)), indent: chip + Px(Tokens.Get("space.1")));
        var c = CaptureUi.Color(l.Swatch);
        var sw = new RectangleF(second.X + Px(Tokens.Get("space.1")), second.Y + (second.Height - chip) / 2, chip, chip);
        to.Add(new(sw, g => Fill(g, Paint.Of(c), sw)));
    }
}

/// 지연 캡처의 남은 시간. 포커스를 가져가지 않아 열린 메뉴가 닫히지 않는다. 누르거나 Esc면 취소한다.
internal sealed class CaptureCountdown(CoreBridge bridge)
{
    private sealed class Disc(Action click) : LayeredWindow(clickThrough: false)
    {
        protected override nint? OnMessage(uint msg, nint w, nint l)
        {
            if (msg != Native.WM_LBUTTONDOWN) return null;
            click();
            return 0;
        }
    }

    private Disc? disc;
    private EscapeKey? escape;

    private void Cancel() => bridge.Capture("countdown", new() { ["id"] = "cancel" });

    public void Apply(CountdownVm vm)
    {
        if (!vm.Visible)
        {
            disc?.Dispose();
            escape?.Dispose();
            (disc, escape) = (null, null);
            return;
        }
        escape ??= new EscapeKey(Cancel);
        disc ??= new Disc(Cancel);
        var r = Native.ToPhysical(vm.Area);
        var side = (int)(Tokens.Get("capture.countdown.size") * Native.Monitor(Native.MonitorOf(r)).Scale);
        using var img = LayeredWindow.Canvas(side, side);
        using (var g = Graphics.FromImage(img))
        {
            g.SmoothingMode = SmoothingMode.AntiAlias;
            g.TextRenderingHint = TextRenderingHint.AntiAlias;
            using var back = new SolidBrush(Color.FromArgb(153, 0, 0, 0));
            using var font = new Font("Segoe UI Semibold", side / 2f, GraphicsUnit.Pixel);
            using var mid = new StringFormat { Alignment = StringAlignment.Center, LineAlignment = StringAlignment.Center };
            g.FillEllipse(back, 0, 0, side - 1, side - 1);
            g.DrawString($"{vm.Seconds}", font, Brushes.White, new RectangleF(0, 0, side, side), mid);
        }
        disc.Present(img, new Point(r.X + (r.Width - side) / 2, r.Y + (r.Height - side) / 2));
        Native.SetWindowTextW(disc.Hwnd, $"{vm.Seconds}");
    }
}
