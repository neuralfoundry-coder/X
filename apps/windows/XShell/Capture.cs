// 캡처 화면들이 함께 쓰는 것: 라우팅, 코어 이미지 빌리기, 버튼, 떠 있는 막대 (specs/08 §7).
using System.Drawing;
using System.Drawing.Imaging;
using System.Runtime.InteropServices.WindowsRuntime;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Automation;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Controls.Primitives;
using Microsoft.UI.Xaml.Media.Imaging;

namespace XShell;

public sealed class CaptureViews(CoreBridge bridge)
{
    private readonly CaptureOverlay overlay = new(bridge);
    private readonly CaptureCountdown countdown = new(bridge);
    private readonly CaptureThumbs thumbs = new(bridge);
    private readonly CapturePins pins = new(bridge);
    private readonly CaptureEditor editor = new(bridge);
    private readonly CaptureRecord record = new(bridge);
    private readonly CaptureScroll scroll = new(bridge);
    private readonly CaptureWindows windows = new(bridge);

    public void Route(string kind, string json)
    {
        switch (kind)
        {
            case "capture.overlay": overlay.Apply(Vm.Parse<CaptureOverlayVm>(json)); break;
            case "capture.countdown": countdown.Apply(Vm.Parse<CountdownVm>(json)); break;
            case "capture.thumbs": thumbs.Apply(Vm.Parse<ThumbsVm>(json)); break;
            case "capture.pins": pins.Apply(Vm.Parse<PinsVm>(json)); break;
            case "capture.editor": editor.Apply(Vm.Parse<MarkupVm>(json)); break;
            case "capture.record": record.Apply(Vm.Parse<RecordVm>(json)); break;
            case "capture.scroll": scroll.Apply(Vm.Parse<ScrollVm>(json)); break;
            case "capture.permission": windows.Permission(Vm.Parse<PermissionVm>(json)); break;
            case "capture.history": windows.History(Vm.Parse<HistoryVm>(json)); break;
            case "capture.code": windows.Code(Vm.Parse<CodeVm>(json)); break;
            case "capture.shutter": Shutter.Play(); break;
            default: System.Diagnostics.Debug.WriteLine($"X: 알 수 없는 뷰 {kind}"); break;
        }
    }
}

/// 코어가 가진 이미지. 알파를 곱하지 않은 RGBA를 빌려, 그리기 쪽이 쓰는 곱한 BGRA로 옮긴다 (ADR-004).
internal static unsafe class Frames
{
    /// 빌린 동안만 `read`가 돈다. 이미 버린 이미지면 거짓이다.
    private delegate void Reader(byte* rgba, int w, int h);

    private static bool Borrow(FrameRef? r, Reader read)
    {
        if (r is null || r.Id == 0) return false;
        Ffi.CallStatus st = default;
        var b = Ffi.uniffi_x_ffi_fn_func_frame_acquire(r.Id, &st);
        Ffi.Check(st);
        // ptr u64, len u64, w u32, h u32 (큰 끝 먼저)
        var raw = Ffi.LiftOption(b);
        if (raw.Length != 24) return false;
        try
        {
            var ptr = System.Buffers.Binary.BinaryPrimitives.ReadUInt64BigEndian(raw);
            var len = System.Buffers.Binary.BinaryPrimitives.ReadUInt64BigEndian(raw.AsSpan(8));
            var w = System.Buffers.Binary.BinaryPrimitives.ReadUInt32BigEndian(raw.AsSpan(16));
            var h = System.Buffers.Binary.BinaryPrimitives.ReadUInt32BigEndian(raw.AsSpan(20));
            if (ptr == 0 || w == 0 || h == 0 || (ulong)w * h * 4 != len) return false;
            read((byte*)ptr, checked((int)w), checked((int)h));
            return true;
        }
        finally
        {
            Ffi.CallStatus done = default;
            Ffi.uniffi_x_ffi_fn_func_frame_release(r.Id, &done);
        }
    }

    /// RGBA → 곱한 BGRA
    private static void Convert(byte* src, byte* dst, long pixels)
    {
        for (long i = 0; i < pixels; i++, src += 4, dst += 4)
        {
            int a = src[3];
            if (a == 255) (dst[0], dst[1], dst[2], dst[3]) = (src[2], src[1], src[0], 255);
            else (dst[0], dst[1], dst[2], dst[3]) = ((byte)((src[2] * a + 127) / 255), (byte)((src[1] * a + 127) / 255), (byte)((src[0] * a + 127) / 255), (byte)a);
        }
    }

    /// GDI+로 그릴 사본.
    public static Bitmap? Bitmap(FrameRef? r)
    {
        Bitmap? made = null;
        Borrow(r, (p, w, h) =>
        {
            made = new Bitmap(w, h, PixelFormat.Format32bppPArgb);
            var d = made.LockBits(new Rectangle(0, 0, w, h), ImageLockMode.WriteOnly, PixelFormat.Format32bppPArgb);
            // 32비트 그림은 줄 끝에 채움이 없다.
            Convert(p, (byte*)d.Scan0, (long)w * h);
            made.UnlockBits(d);
        });
        return made;
    }

    /// 창에 넣을 사본.
    public static WriteableBitmap? Source(FrameRef? r)
    {
        WriteableBitmap? made = null;
        Borrow(r, (p, w, h) =>
        {
            var buf = new byte[checked(w * h * 4)];
            fixed (byte* d = buf) Convert(p, d, (long)w * h);
            made = Source(buf, w, h);
        });
        return made;
    }

    /// 곱한 BGRA에서.
    public static WriteableBitmap Source(byte[] bgra, int w, int h)
    {
        var made = new WriteableBitmap(w, h);
        using (var s = made.PixelBuffer.AsStream()) s.Write(bgra, 0, bgra.Length);
        made.Invalidate();
        return made;
    }

    public static WriteableBitmap Source(Bitmap b)
    {
        var buf = new byte[checked(b.Width * b.Height * 4)];
        var d = b.LockBits(new Rectangle(0, 0, b.Width, b.Height), ImageLockMode.ReadOnly, PixelFormat.Format32bppPArgb);
        System.Runtime.InteropServices.Marshal.Copy(d.Scan0, buf, 0, buf.Length);
        b.UnlockBits(d);
        return Source(buf, b.Width, b.Height);
    }

    /// RGBA 바이트열에서 (돋보기).
    public static Bitmap FromRgba(byte[] rgba, int w, int h)
    {
        var b = new Bitmap(w, h, PixelFormat.Format32bppPArgb);
        if (rgba.Length < w * h * 4) return b;
        var d = b.LockBits(new Rectangle(0, 0, w, h), ImageLockMode.WriteOnly, PixelFormat.Format32bppPArgb);
        fixed (byte* s = rgba) Convert(s, (byte*)d.Scan0, (long)w * h);
        b.UnlockBits(d);
        return b;
    }
}

/// 같은 이미지를 매번 새로 옮기지 않게 한다.
internal sealed class FrameSlot
{
    private ulong id;
    public WriteableBitmap? Image { get; private set; }

    /// 바뀌었으면 참.
    public bool Set(FrameRef? r)
    {
        var next = r?.Id ?? 0;
        if (next == id && (next == 0 || Image is not null)) return false;
        id = next;
        Image = Frames.Source(r);
        return true;
    }
}

internal static class CaptureUi
{
    /// 뷰 모델의 버튼 하나. 켜진 것은 켜진 토글로 보여 화면 낭독기도 상태를 읽는다.
    public static ButtonBase Button(ButtonVm vm, Action<string> run, bool iconOnly = true)
    {
        ButtonBase b = vm.On ? new ToggleButton { IsChecked = true } : new Button();
        double side = Tokens.Get("capture.button.size"), icon = Tokens.Get("capture.button.icon");
        var glyph = vm.Icon.Length > 0 ? Icons.Element(vm.Icon, icon) : null;
        if (iconOnly && glyph is not null)
        {
            b.Content = glyph;
            (b.Width, b.Height, b.Padding) = (side, side, new Thickness(0));
        }
        else b.Content = glyph is null ? vm.Label : Ui.Row(Tokens.Get("space.1"), glyph, Ui.Text(vm.Label, wrap: false));
        b.IsEnabled = vm.Disabled is null;
        AutomationProperties.SetName(b, vm.Label);
        if (vm.Disabled is { Length: > 0 } why) AutomationProperties.SetHelpText(b, why);
        ToolTipService.SetToolTip(b, vm.Disabled is { Length: > 0 } w ? $"{vm.Label} — {w}" : vm.Label);
        b.Click += (_, _) => run(vm.Id);
        return b;
    }

    public static MenuFlyout Menu(IEnumerable<ButtonVm> items, Action<string> run) =>
        Ui.Flyout(items.Select(b => (b.Label, b.Disabled is null, b.On, (Action)(() => run(b.Id)))));

    public static byte[] Rgba(Windows.UI.Color c) => [c.R, c.G, c.B, c.A];

    public static Windows.UI.Color Color(byte[] c) =>
        c.Length == 4 ? Windows.UI.Color.FromArgb(c[3], c[0], c[1], c[2]) : Windows.UI.Color.FromArgb(255, 0, 0, 0);
}

/// 영역 아래에 뜨는 도구 막대 (오버레이 도구, 녹화 옵션, 스크롤 진행).
internal sealed class CaptureBar : PopupWindow
{
    private readonly ContentControl host = new() { IsTabStop = false };

    /// 글쇠 이름. 처리했으면 참을 돌려준다. 초점을 받는 막대만 부른다.
    public Func<string, bool>? OnKey { get; set; }

    public CaptureBar(bool activates) : base(activates)
    {
        var root = new Grid { Padding = new Thickness(Tokens.Get("space.2"), Tokens.Get("space.1"), Tokens.Get("space.2"), Tokens.Get("space.1")) };
        root.Children.Add(host);
        root.PreviewKeyDown += (_, e) => e.Handled = OnKey?.Invoke(Keys.Name((int)e.Key)) == true;
        Ui.SetContent(this, root);
    }

    private (int W, int H) Fill(IEnumerable<UIElement?> items, double scale)
    {
        host.Content = Ui.Row(Tokens.Get("space.1"), [.. items]);
        var root = (FrameworkElement)Content;
        root.Measure(new(double.PositiveInfinity, double.PositiveInfinity));
        return ((int)Math.Ceiling(root.DesiredSize.Width * scale) + 2, (int)Math.Ceiling(root.DesiredSize.Height * scale) + 2);
    }

    /// `area` 아래에, 자리가 없으면 안쪽 아래에 놓는다.
    public void ShowUnder(AreaVm area, IEnumerable<UIElement?> items, bool activate = false)
    {
        var r = Native.ToPhysical(area);
        var (work, _, scale) = Native.Monitor(Native.MonitorOf(r));
        var (w, h) = Fill(items, scale);
        var gap = (int)(Tokens.Get("space.3") * scale);
        var y = r.Bottom + gap;
        if (y + h > work.Bottom) y = Math.Min(r.Bottom, work.Bottom) - h - gap;
        var x = Math.Clamp(r.X + r.Width / 2 - w / 2, work.Left, Math.Max(work.Right - w, work.Left));
        ShowAt(new(x, y, w, h), activate);
    }

    /// 물리 좌표의 점 아래에 가운데를 맞춰, `within`을 벗어나지 않게 놓는다.
    public void ShowAtPoint(double x, double y, Rectangle within, double scale, IEnumerable<UIElement?> items)
    {
        var (w, h) = Fill(items, scale);
        ShowAt(new((int)Math.Clamp(x - w / 2.0, within.Left, Math.Max(within.Right - w, within.Left)),
            (int)Math.Clamp(y, within.Top, Math.Max(within.Bottom - h, within.Top)), w, h), activate: false);
    }
}

/// 셔터 소리. 시스템에 정해진 소리가 없어 짧은 잡음 두 번을 만들어 쓴다.
internal static class Shutter
{
    // 재생하는 동안 메모리가 옮겨지지 않게 고정해 둔다.
    private static readonly byte[] Wave = Make();

    public static void Play() => Native.PlaySoundW(Wave, 0, 0x4 | 0x1 | 0x2); // SND_MEMORY | SND_ASYNC | SND_NODEFAULT

    private static byte[] Make()
    {
        const int rate = 22050, count = rate * 9 / 100;
        var b = GC.AllocateUninitializedArray<byte>(44 + count * 2, pinned: true);
        using var w = new BinaryWriter(new MemoryStream(b));
        w.Write("RIFF"u8); w.Write(36 + count * 2); w.Write("WAVEfmt "u8);
        w.Write(16); w.Write((short)1); w.Write((short)1); w.Write(rate); w.Write(rate * 2); w.Write((short)2); w.Write((short)16);
        w.Write("data"u8); w.Write(count * 2);
        var noise = new Random(1);
        for (var i = 0; i < count; i++)
        {
            double t = (double)i / rate, second = t - 0.045;
            var level = Math.Exp(-t * 160) + (second > 0 ? 0.7 * Math.Exp(-second * 160) : 0);
            w.Write((short)((noise.NextDouble() * 2 - 1) * level * 6000));
        }
        return b;
    }
}

/// 떠 있는 동안만 Esc를 전역으로 받는다 (FR-CAP-006). 포커스를 옮기지 않는다.
internal sealed class EscapeKey : NativeWindow
{
    private readonly Action run;

    public EscapeKey(Action run) : base(Native.WS_EX_TOOLWINDOW)
    {
        this.run = run;
        Native.RegisterHotKey(Hwnd, 1, 0, 0x1B);
    }

    protected override nint? OnMessage(uint msg, nint w, nint l)
    {
        if (msg != Native.WM_HOTKEY) return null;
        run();
        return 0;
    }

    public override void Dispose()
    {
        Native.UnregisterHotKey(Hwnd, 1);
        base.Dispose();
    }
}
