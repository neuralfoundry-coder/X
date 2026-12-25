// 녹화 화면 (FR-CAP-050–060): 시작 전 옵션 막대, 영역 테두리, 자르기. 그리고 스크롤 캡처의 진행 표시.
using System.Drawing;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Automation;
using Microsoft.UI.Xaml.Controls;
using Windows.Media.Core;
using Windows.Media.Playback;

namespace XShell;

internal sealed class CaptureRecord(CoreBridge bridge)
{
    private const int Line = 2;
    private CaptureBar? bar;
    private LayeredWindow? border;
    private TrimWindow? trim;

    private void Send(string id, params (string Key, object? Value)[] extra)
    {
        var d = new Dictionary<string, object?> { ["id"] = id };
        foreach (var (k, v) in extra) d[k] = v;
        bridge.Capture("record", d);
    }

    public void Apply(RecordVm vm)
    {
        if (vm.Phase == "setup") Options(vm);
        else bar?.Dismiss();
        if (vm.Phase is "setup" or "recording" && vm.ShowBorder) Border(vm);
        else border?.Hide();
        if (vm.Phase == "trim") trim ??= new TrimWindow(vm, Send);
        else
        {
            trim?.Finish();
            trim = null;
        }
    }

    private void Options(RecordVm vm)
    {
        bar ??= new CaptureBar(activates: true)
        {
            OnKey = k =>
            {
                if (k is not ("enter" or "escape")) return false;
                Send(k == "enter" ? "start" : "cancel");
                return true;
            },
        };
        List<UIElement?> items = [.. vm.Toggles.Select(b => CaptureUi.Button(b, id => Send(id)))];
        items.Add(CaptureUi.Button(new() { Id = "cancel", Label = vm.Cancel }, id => Send(id), iconOnly: false));
        items.Add(CaptureUi.Button(new() { Id = "start", Icon = "icon.capture.record", Label = vm.Start }, id => Send(id), iconOnly: false));
        bar.ShowUnder(vm.Area, items, activate: !bar.Shown);
    }

    /// 클릭은 통과하고 녹화에는 들어가지 않는다 (PAL이 X의 창을 뺀다).
    private void Border(RecordVm vm)
    {
        border ??= new LayeredWindow(clickThrough: true);
        var r = Native.ToPhysical(vm.Area);
        var line = Math.Max((int)(Line * Native.Monitor(Native.MonitorOf(r)).Scale), 1);
        r.Inflate(line, line);
        using var img = LayeredWindow.Canvas(r.Width, r.Height);
        using (var g = Graphics.FromImage(img))
        using (var pen = new Pen(Paint.Of(Tokens.Color(vm.Phase == "recording" && !vm.Paused ? "color.status.critical" : "color.brand")), line))
            g.DrawRectangle(pen, line / 2f, line / 2f, r.Width - line, r.Height - line);
        border.Present(img, r.Location);
    }
}

/// 앞뒤 자르기. 창을 그냥 닫으면 자르지 않고 저장한다. 녹화를 잃지 않게 한다.
internal sealed class TrimWindow
{
    public delegate void Send(string id, params (string Key, object? Value)[] extra);

    private readonly PlainWindow window;
    private readonly MediaPlayer player = new() { AutoPlay = false };
    private readonly Slider head, tail;
    private readonly TextBlock label = Ui.Text("", "mono", wrap: false);
    private bool done;

    public TrimWindow(RecordVm vm, Send send)
    {
        (head, tail) = (Handle(vm, vm.StartMs), Handle(vm, vm.EndMs));
        // 겹치지 않게 밀어낸다.
        head.ValueChanged += (_, _) => { if (tail.Value < head.Value) tail.Value = head.Value; Seek(head); };
        tail.ValueChanged += (_, _) => { if (head.Value > tail.Value) head.Value = tail.Value; Seek(tail); };
        var save = Ui.Button(vm.Save, () => send("save", ("start_ms", (ulong)head.Value), ("end_ms", (ulong)tail.Value)));
        save.Style = (Style)Application.Current.Resources["AccentButtonStyle"];
        var view = new MediaPlayerElement { AreTransportControlsEnabled = true, Stretch = Microsoft.UI.Xaml.Media.Stretch.Uniform };
        view.SetMediaPlayer(player);
        player.Source = MediaSource.CreateFromUri(new Uri(vm.Path));
        var root = new Grid { RowSpacing = Tokens.Get("space.2"), Padding = new Thickness(Tokens.Get("space.3")) };
        FrameworkElement[] rows = [view, head, tail, Ui.Split(label, Ui.Row(Tokens.Get("space.2"), Ui.Button(vm.Discard, () => send("discard")), save))];
        for (var i = 0; i < rows.Length; i++)
        {
            root.RowDefinitions.Add(new() { Height = i == 0 ? new GridLength(1, GridUnitType.Star) : GridLength.Auto });
            Grid.SetRow(rows[i], i);
            root.Children.Add(rows[i]);
        }
        window = new PlainWindow(Tokens.Get("capture.trim.width"), Tokens.Get("capture.trim.height"),
            () => { if (!done) send("save", ("start_ms", 0ul), ("end_ms", vm.DurationMs)); }) { Title = vm.RangeLabel };
        Ui.SetContent(window, root);
        Label();
        window.Reveal();
    }

    private static Slider Handle(RecordVm vm, ulong value)
    {
        var s = new Slider { Minimum = 0, Maximum = vm.DurationMs, StepFrequency = 10, SmallChange = 100, LargeChange = 1000, Value = value, IsThumbToolTipEnabled = false };
        AutomationProperties.SetName(s, vm.RangeLabel);
        return s;
    }

    private void Seek(Slider s)
    {
        player.Pause();
        player.PlaybackSession.Position = TimeSpan.FromMilliseconds(s.Value);
        Label();
    }

    private void Label()
    {
        static string T(double ms) => $"{(int)(ms / 60_000)}:{ms / 1000 % 60:00.0}";
        label.Text = $"{T(head.Value)} – {T(tail.Value)}";
    }

    public void Finish()
    {
        done = true;
        player.Pause();
        // 파일을 놓아 코어가 옮기거나 지울 수 있게 한다.
        player.Source = null;
        player.Dispose();
        window.Discard();
    }
}

internal sealed class CaptureScroll(CoreBridge bridge)
{
    private CaptureBar? bar;

    public void Apply(ScrollVm vm)
    {
        if (!vm.Visible)
        {
            bar?.Dismiss();
            return;
        }
        bar ??= new CaptureBar(activates: false);
        bar.ShowUnder(vm.Area, [Ui.Text(vm.Text, wrap: false),
            CaptureUi.Button(new() { Id = "stop", Icon = "icon.capture.stop", Label = vm.Stop }, id => bridge.Capture("scroll", new() { ["id"] = id }), iconOnly: false)]);
    }
}
