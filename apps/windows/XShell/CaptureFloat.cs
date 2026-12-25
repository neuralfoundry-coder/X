// 떠 있는 캡처: 구석에 쌓이는 썸네일 (FR-CAP-020–024)과 고정 창 (FR-CAP-040–043).
using System.Drawing;
using System.Drawing.Drawing2D;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Automation;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Media;
using Windows.ApplicationModel.DataTransfer;
using Windows.Storage;

namespace XShell;

/// 올리면 버튼, 두 번 누르면 열기, 끌면 파일, 옆으로 밀면 닫기. 오른쪽 클릭 메뉴에도 같은 동작이 있다.
internal sealed class CaptureThumbs(CoreBridge bridge)
{
    private sealed class Card : UserControl
    {
        private readonly Action<string> act;
        private readonly FrameSlot slot = new();
        private readonly Microsoft.UI.Xaml.Controls.Image image = new() { Stretch = Stretch.Uniform };
        private readonly Border bar = new() { Opacity = 0, VerticalAlignment = VerticalAlignment.Bottom, HorizontalAlignment = HorizontalAlignment.Center };
        private string? file;
        private double swipe;

        public Card(Action<string> act)
        {
            this.act = act;
            bar.Margin = new Thickness(Tokens.Get("space.2"));
            bar.Padding = new Thickness(Tokens.Get("space.1"));
            bar.CornerRadius = new CornerRadius(Tokens.Get("radius.medium"));
            var root = new Grid { Background = new SolidColorBrush(Windows.UI.Color.FromArgb(153, 0, 0, 0)), CornerRadius = new CornerRadius(Tokens.Get("radius.medium")) };
            root.Children.Add(image);
            root.Children.Add(bar);
            Content = root;
            PointerEntered += (_, _) => { bar.Opacity = 1; act("enter"); };
            PointerExited += (_, _) => { bar.Opacity = 0; swipe = 0; act("leave"); };
            DoubleTapped += (_, _) => act("open");
            PointerWheelChanged += (_, e) =>
            {
                var p = e.GetCurrentPoint(this).Properties;
                if (!p.IsHorizontalMouseWheel) return;
                e.Handled = true;
                swipe += p.MouseWheelDelta;
                if (Math.Abs(swipe) < 240) return;
                swipe = 0;
                act("close");
            };
            DragStarting += Drag;
            // 놓은 곳에서 받았을 때만 옮겨 간 것으로 본다.
            DropCompleted += (_, e) => { if (e.DropResult != DataPackageOperation.None) act("dragged"); };
        }

        private async void Drag(UIElement s, DragStartingEventArgs e)
        {
            if (file is not { } f) { e.Cancel = true; return; }
            var wait = e.GetDeferral();
            try
            {
                e.Data.SetStorageItems([await StorageFile.GetFileFromPathAsync(f)]);
                e.Data.RequestedOperation = DataPackageOperation.Copy;
            }
            // 파일이 그사이 지워졌다.
            catch (Exception x) when (x is IOException or UnauthorizedAccessException) { e.Cancel = true; }
            finally { wait.Complete(); }
        }

        public void Apply(ThumbVm t)
        {
            if (slot.Set(t.Image)) image.Source = slot.Image;
            file = t.File;
            CanDrag = file is not null;
            AutomationProperties.SetName(this, t.Label);
            bar.Background = (Microsoft.UI.Xaml.Media.Brush)Application.Current.Resources["SolidBackgroundFillColorBaseBrush"];
            bar.Child = Ui.Row(Tokens.Get("space.1"), [.. t.Buttons.Select(b => CaptureUi.Button(b, act))]);
            ContextFlyout = CaptureUi.Menu(t.Buttons, act);
        }
    }

    private readonly Dictionary<long, Card> cards = [];
    private PopupWindow? window;
    private nint monitor;

    public void Apply(ThumbsVm vm)
    {
        foreach (var id in cards.Keys.Except(vm.Items.Select(t => t.Id)).ToList()) cards.Remove(id);
        if (vm.Items.Length == 0)
        {
            window?.Dismiss();
            return;
        }
        bool top = vm.Corner.StartsWith("top"), left = vm.Corner.EndsWith("left");
        double width = Tokens.Get("capture.thumb.width"), gap = Tokens.Get("space.2"), total = -gap;
        var col = Ui.Column(gap);
        // 새것이 먼저 온다. 구석에 가장 가깝게 둔다.
        foreach (var t in top ? vm.Items : Enumerable.Reverse(vm.Items))
        {
            if (!cards.TryGetValue(t.Id, out var c)) cards[t.Id] = c = new Card(a => bridge.Capture("thumb", new() { ["id"] = t.Id, ["action"] = a }));
            c.Apply(t);
            c.Width = width;
            c.Height = Math.Clamp(width * t.Image.H / Math.Max(t.Image.W, 1), Tokens.Get("capture.thumb.min_height"), Tokens.Get("capture.thumb.max_height"));
            total += c.Height + gap;
            (c.Parent as Panel)?.Children.Remove(c);
            col.Children.Add(c);
        }
        window ??= new PopupWindow(activates: false);
        if (!window.Shown) monitor = Native.PointerMonitor();
        Ui.SetContent(window, col);
        var (work, _, scale) = Native.Monitor(monitor);
        int w = (int)(width * scale), h = Math.Min((int)(total * scale), work.Height), m = (int)(Tokens.Get("space.4") * scale);
        window.ShowAt(new(left ? work.Left + m : work.Right - w - m, top ? work.Top + m : work.Bottom - h - m, w, h), activate: false);
    }
}

internal sealed class CapturePins(CoreBridge bridge)
{
    private readonly Dictionary<long, PinWindow> pins = [];

    public void Apply(PinsVm vm)
    {
        foreach (var id in pins.Keys.Except(vm.Items.Select(p => p.Id)).ToList())
        {
            pins[id].Dispose();
            pins.Remove(id);
        }
        foreach (var p in vm.Items)
        {
            void Act(string action, params (string Key, object? Value)[] extra)
            {
                var d = new Dictionary<string, object?> { ["id"] = p.Id, ["action"] = action };
                foreach (var (k, v) in extra) d[k] = v;
                bridge.Capture("pin", d);
            }
            var fresh = !pins.TryGetValue(p.Id, out var w);
            w ??= pins[p.Id] = new PinWindow(Act);
            w.Apply(p);
            // 캡처에서 고정 창을 남길지 정할 때 코어가 쓴다.
            if (fresh) Act("window", ("number", (long)(uint)w.Hwnd));
        }
    }
}

/// 끌어 옮기고, 모서리를 끌거나 휠로 크기, Alt+휠로 불투명도, 두 번 누르면 닫기.
internal sealed class PinWindow : LayeredWindow
{
    public delegate void Action_(string action, params (string Key, object? Value)[] extra);

    private readonly Action_ act;
    private PinVm vm = new();
    private Bitmap? image;
    private ulong frame;
    private Rectangle at;
    private ClickCounter clicks;
    /// 끌기: 누른 자리(창 안)와, 크기를 바꿀 때 그대로 두는 맞은편 모서리.
    private Point? grab;
    private Point? anchor;

    public PinWindow(Action_ act) : base(clickThrough: false)
    {
        this.act = act;
        Native.ImmAssociateContext(Hwnd, 0);
    }

    public override void Dispose()
    {
        base.Dispose();
        image?.Dispose();
    }

    public void Apply(PinVm p)
    {
        if (image is null || frame != p.Image.Id)
        {
            image?.Dispose();
            (image, frame) = (Frames.Bitmap(p.Image), p.Image.Id);
        }
        vm = p;
        Native.SetWindowTextW(Hwnd, p.Label);
        var ex = Native.GetWindowLongPtrW(Hwnd, Native.GWL_EXSTYLE);
        var want = p.ClickThrough ? ex | Native.WS_EX_TRANSPARENT : ex & ~(nint)Native.WS_EX_TRANSPARENT;
        if (want != ex) Native.SetWindowLongPtrW(Hwnd, Native.GWL_EXSTYLE, want);
        // 끄는 중에는 사용자가 잡은 자리가 먼저다.
        if (grab is null) at = Native.ToPhysical(p.Frame);
        Draw(InterpolationMode.HighQualityBicubic);
    }

    private void Draw(InterpolationMode quality)
    {
        using var b = Canvas(at.Width, at.Height);
        using (var g = Graphics.FromImage(b))
        {
            g.InterpolationMode = quality;
            g.PixelOffsetMode = PixelOffsetMode.Half;
            if (image is not null) g.DrawImage(image, new Rectangle(0, 0, b.Width, b.Height));
            using var line = new Pen(Color.FromArgb(90, 128, 128, 128));
            g.DrawRectangle(line, 0, 0, b.Width - 1, b.Height - 1);
        }
        Present(b, at.Location, vm.Opacity);
    }

    private static Point Pointer()
    {
        Native.GetCursorPos(out var p);
        return new(p.X, p.Y);
    }

    protected override nint? OnMessage(uint msg, nint w, nint l)
    {
        switch (msg)
        {
            case Native.WM_LBUTTONDOWN: Down(new((short)l, (short)(l >> 16))); return 0;
            case Native.WM_MOUSEMOVE: Drag(); return 0;
            case Native.WM_LBUTTONUP: Native.ReleaseCapture(); return 0;
            // 놓았거나 다른 창이 마우스를 가져갔다.
            case Native.WM_CAPTURECHANGED:
                if (grab is null) return 0;
                (grab, anchor) = (null, null);
                Moved();
                return 0;
            case Native.WM_MOUSEWHEEL:
                var d = (short)(w >> 16) / 120.0 * 0.05;
                if (Native.Modifiers().Contains("alt")) act("opacity", ("value", vm.Opacity + d));
                else act("zoom", ("factor", 1 + d));
                return 0;
            case Native.WM_RBUTTONUP:
                var p = Pointer();
                NativeMenu.Show(Hwnd, p.X, p.Y, [.. vm.Menu.Select(b => (b.Label, b.Disabled is null, b.On, (Action?)(() => act(b.Id))))]);
                return 0;
            case Native.WM_KEYDOWN: return Key((int)w) ? 0 : null;
            default: return null;
        }
    }

    private void Down(Point p)
    {
        Native.SetForegroundWindow(Hwnd);
        if (clicks.Press(Pointer().X, Pointer().Y) == 2) { act("close"); return; }
        var z = (int)(Tokens.Get("capture.handle") * 2 * Native.Monitor(Native.MonitorOf(at)).Scale);
        bool left = p.X < z, right = p.X > at.Width - z, top = p.Y < z, bottom = p.Y > at.Height - z;
        (grab, anchor) = (p, (left || right) && (top || bottom) ? new Point(left ? at.Right : at.Left, top ? at.Bottom : at.Top) : null);
        Native.SetCapture(Hwnd);
    }

    private void Drag()
    {
        if (grab is not { } g) return;
        var m = Pointer();
        if (anchor is { } a)
        {
            var ratio = (double)at.Height / Math.Max(at.Width, 1);
            var width = Math.Max(Math.Max(Math.Abs(m.X - a.X), Math.Abs(m.Y - a.Y) / Math.Max(ratio, 0.001)), Tokens.Get("space.6"));
            int w = (int)width, h = Math.Max((int)(width * ratio), 1);
            at = new(m.X < a.X ? a.X - w : a.X, m.Y < a.Y ? a.Y - h : a.Y, w, h);
            Draw(InterpolationMode.Bilinear);
            return;
        }
        Place(m.X - g.X, m.Y - g.Y);
    }

    private void Place(int x, int y)
    {
        at.Location = new(x, y);
        Native.SetWindowPos(Hwnd, 0, x, y, 0, 0, Native.SWP_NOSIZE | Native.SWP_NOACTIVATE | 0x4 /* SWP_NOZORDER */);
    }

    private void Moved()
    {
        var (x, y) = Native.ToLogical(at.X, at.Y);
        act("moved", ("x", (double)x), ("y", (double)y), ("w", at.Width / Native.Monitor(Native.MonitorOf(at)).Scale));
    }

    private bool Key(int vk)
    {
        var mods = Native.Modifiers();
        var name = Keys.Name(vk);
        if (mods.Contains("ctrl"))
        {
            if (name is not ("c" or "s" or "w")) return false;
            act(name switch { "c" => "copy", "s" => "save", _ => "close" });
            return true;
        }
        var step = mods.Contains("shift") ? 10 : 1;
        switch (name)
        {
            case "escape" or "delete": act("close"); return true;
            case "left": Place(at.X - step, at.Y); break;
            case "right": Place(at.X + step, at.Y); break;
            case "up": Place(at.X, at.Y - step); break;
            case "down": Place(at.X, at.Y + step); break;
            default: return false;
        }
        Moved();
        return true;
    }
}
