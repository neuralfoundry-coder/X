// 앱 수명주기와 뷰 라우팅. 판단은 모두 코어가 하고, 셸은 그리기와 의도 전달만 한다 (07 §8.2).
using System.Diagnostics;
using System.Text.Json;
using Microsoft.UI.Dispatching;
using Microsoft.UI.Xaml;
using Microsoft.Windows.AppLifecycle;
using Windows.ApplicationModel.Activation;

namespace XShell;

public partial class App : Application
{
    private DispatcherQueue ui = null!;
    private CoreBridge bridge = null!;
    private Router router = null!;

    public App() => InitializeComponent();

    protected override void OnLaunched(Microsoft.UI.Xaml.LaunchActivatedEventArgs e)
    {
        ui = DispatcherQueue.GetForCurrentThread();
        // 창을 모두 닫아도 상주한다.
        DispatcherShutdownMode = DispatcherShutdownMode.OnExplicitShutdown;
        bridge = new CoreBridge();
        router = new Router(bridge, this);
        // 코어 콜백은 임의 스레드에서 온다. UI 스레드로 옮긴다.
        bridge.Start((kind, json) => ui.TryEnqueue(() => router.Route(kind, json)));
        AppInstance.GetCurrent().Activated += (_, a) => ui.TryEnqueue(() => Open(a));
        Open(AppInstance.GetCurrent().GetActivatedEventArgs());
        // 로그아웃과 종료를 비정상 종료로 세지 않게 한다.
        AppDomain.CurrentDomain.ProcessExit += (_, _) => bridge.Shutdown();
    }

    /// `x://run/<id>?k=v` (FR-CMD-014), `x://settings/<path>` (FR-SET-052)
    private void Open(AppActivationArguments a)
    {
        string? link = a.Data switch
        {
            IProtocolActivatedEventArgs p => p.Uri.OriginalString,
            // 패키지 없이 등록한 URL은 명령줄로 온다.
            ILaunchActivatedEventArgs l => l.Arguments.Split(' ').Select(s => s.Trim('"')).FirstOrDefault(s => s.StartsWith("x://")),
            _ => null,
        };
        if (link is null || !Uri.TryCreate(link, UriKind.Absolute, out var u)) return;
        var path = Uri.UnescapeDataString(u.AbsolutePath.Trim('/'));
        switch (u.Host)
        {
            case "run":
                var args = new Dictionary<string, object?>();
                foreach (var kv in u.Query.TrimStart('?').Split('&', StringSplitOptions.RemoveEmptyEntries))
                {
                    var p = kv.Split('=', 2);
                    args[Uri.UnescapeDataString(p[0])] = p.Length > 1 ? Uri.UnescapeDataString(p[1].Replace('+', ' ')) : "";
                }
                // Windows는 URL을 연 앱을 알려 주지 않는다.
                bridge.Invoke(path, args, "url:unknown");
                break;
            case "settings":
                bridge.Invoke("settings.window.open", new() { ["path"] = path }, "settings");
                break;
        }
    }

    public void Quit()
    {
        router.Dispose();
        bridge.Shutdown();
        Exit();
    }

    public void Restart()
    {
        router.Dispose();
        bridge.Shutdown();
        // 사본 하나 규칙 때문에 등록을 먼저 푼다.
        AppInstance.GetCurrent().UnregisterKey();
        if (Environment.ProcessPath is { } exe) Process.Start(new ProcessStartInfo(exe) { UseShellExecute = false });
        Exit();
    }
}

/// 뷰 종류 → 화면.
public sealed class Router : IDisposable
{
    private readonly App app;
    private readonly PaletteView palette;
    private readonly HudView hud;
    private readonly TrayView tray;
    private readonly PanelView panel;
    private readonly SheetHost sheets;
    private readonly SettingsView settings;
    private readonly SafeModeView safeMode;
    private readonly ContextWindow context;
    private readonly OverlayHost overlay;
    private readonly MenubarViews menubar;

    public Router(CoreBridge bridge, App app)
    {
        this.app = app;
        palette = new(bridge);
        hud = new(bridge);
        tray = new(bridge);
        panel = new(bridge);
        sheets = new(bridge, panel);
        settings = new(bridge);
        safeMode = new(bridge);
        context = new(bridge);
        overlay = new(bridge);
        menubar = new(bridge);
    }

    public void Dispose() => tray.Dispose();

    public void Route(string kind, string json)
    {
        try
        {
            switch (kind)
            {
                case "palette": palette.Apply(Vm.Parse<PaletteVm>(json)); break;
                case "hud": hud.Show(Vm.Parse<HudVm>(json)); break;
                case "status_items": tray.Apply(Vm.Parse<StatusItemsVm>(json)); break;
                case "panel": panel.Apply(Vm.Parse<PanelVm>(json)); break;
                case "settings": settings.Apply(Vm.Parse<SettingsVm>(json)); break;
                case "safe_mode": safeMode.Apply(Vm.Parse<SafeModeVm>(json)); break;
                case "sheet": sheets.Apply(Vm.Parse<SheetVm>(json)); break;
                case "runner": tray.Apply(Vm.Parse<RunnerVm>(json)); break;
                case "actions":
                    var menu = Vm.Parse<ActionsVm>(json);
                    tray.Apply(menu);
                    panel.Apply(menu);
                    break;
                case "context": context.Apply(json); break;
                case "context_override": context.Ask(Vm.Parse<OverrideVm>(json)); break;
                case "request": Handle(Vm.Parse<ShellRequest>(json)); break;
                default:
                    if (kind.StartsWith("overlay.")) overlay.Route(kind, json);
                    else if (kind.StartsWith("menubar.")) menubar.Route(kind, json);
                    else Debug.WriteLine($"X: 알 수 없는 뷰 {kind}");
                    break;
            }
        }
        catch (JsonException e)
        {
            // 내용은 남기지 않는다. 뷰 모델에는 개인정보가 있을 수 있다.
            Debug.WriteLine($"X: 뷰 모델 해석 실패 {kind} {e.Path}");
        }
    }

    private void Handle(ShellRequest r)
    {
        switch (r.Request)
        {
            case "open_url" when r.Url is { } u: Launch(u); break;
            case "reveal_file" when r.Path is { } p:
                var info = new ProcessStartInfo("explorer.exe") { UseShellExecute = false };
                info.ArgumentList.Add("/select," + p);
                Process.Start(info);
                break;
            case "open_permission_settings" or "request_permission":
                Launch(r.Permission switch
                {
                    "location" => "ms-settings:privacy-location",
                    "notifications" => "ms-settings:notifications",
                    "screen-recording" => "ms-settings:privacy-graphicscaptureprogrammatic",
                    _ => "ms-settings:privacy",
                });
                break;
            case "set_theme":
                Ui.SetTheme(r.Theme switch { "light" => ElementTheme.Light, "dark" => ElementTheme.Dark, _ => ElementTheme.Default });
                break;
            case "quit": app.Quit(); break;
            case "restart": app.Restart(); break;
        }
    }

    private static void Launch(string url)
    {
        // 실행 파일 경로를 여는 통로가 되지 않게 주소만 연다.
        if (!Uri.TryCreate(url, UriKind.Absolute, out var u) || u.IsFile) return;
        try { Process.Start(new ProcessStartInfo(u.AbsoluteUri) { UseShellExecute = true }); }
        catch (System.ComponentModel.Win32Exception e) { Debug.WriteLine($"X: 주소를 열지 못함 {e.NativeErrorCode}"); }
    }
}
