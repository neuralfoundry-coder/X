// HUD (05 HUD). 포커스를 가져가지 않고, 쌓지 않고 내용을 바꾼다. 마우스를 올리면 유지한다.
using Microsoft.UI.Dispatching;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;

namespace XShell;

public sealed class HudView : PopupWindow
{
    private readonly CoreBridge bridge;
    private readonly DispatcherQueueTimer timer;
    private bool hovering;

    public HudView(CoreBridge bridge) : base(activates: false)
    {
        this.bridge = bridge;
        timer = DispatcherQueue.CreateTimer();
        timer.IsRepeating = false;
        timer.Tick += (_, _) => { if (!hovering) Dismiss(); };
    }

    public void Show(HudVm vm)
    {
        var icon = Icons.Element(vm.Icon, 18);
        if (icon is FontIcon f)
            f.Foreground = vm.Kind switch
            {
                "success" => Tokens.Brush("color.status.ok"),
                "warning" => Ui.LevelBrush("warning"),
                "error" => Ui.LevelBrush("critical"),
                _ => Ui.LevelBrush("normal"),
            };
        var row = Ui.Row(Tokens.Get("space.2"), icon, Ui.Text(vm.Text, wrap: false), Action(vm.Action), Action(vm.Secondary));
        row.Padding = new Thickness(Tokens.Get("space.4"), 0, Tokens.Get("space.4"), 0);
        row.HorizontalAlignment = HorizontalAlignment.Center;
        var root = new Grid { Background = Ui.Tint(0) };
        root.Children.Add(row);
        root.PointerEntered += (_, _) => { hovering = true; timer.Stop(); };
        root.PointerExited += (_, _) => { hovering = false; Schedule((int)Tokens.Get("hud.duration_ms")); };
        hovering = false;
        Ui.SetContent(this, root);
        row.Measure(new(double.PositiveInfinity, double.PositiveInfinity));

        var (work, _, scale) = Native.Monitor(Native.PointerMonitor());
        int w = (int)(Math.Max(Tokens.Get("hud.min_width"), row.DesiredSize.Width) * scale), h = (int)(Tokens.Get("hud.height") * scale);
        ShowAt(new(work.X + (work.Width - w) / 2, work.Bottom - (int)(Tokens.Get("hud.bottom_offset") * scale), w, h), activate: false);
        Ui.Announce(root, vm.Text);
        if (vm.Kind == "progress") timer.Stop();
        else Schedule(vm.DurationMs);
    }

    private Button? Action(ActionVm? a) => a is null ? null : Ui.Button(a.Label, () =>
    {
        bridge.Invoke(a.Command, a.ArgsJson, "hud");
        Dismiss();
    });

    private void Schedule(int ms)
    {
        timer.Stop();
        timer.Interval = TimeSpan.FromMilliseconds(Math.Max(ms, 800));
        timer.Start();
    }
}
