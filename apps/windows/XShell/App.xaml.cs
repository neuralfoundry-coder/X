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
    private LayoutWatch? layout;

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
        layout = new LayoutWatch(() => bridge.Settings(new() { ["view"] = "key_layout_changed" }));
        AppInstance.GetCurrent().Activated += (_, a) => ui.TryEnqueue(() => Open(a));
        Open(AppInstance.GetCurrent().GetActivatedEventArgs());
        // 로그아웃과 종료를 비정상 종료로 세지 않게 한다.
        AppDomain.CurrentDomain.ProcessExit += (_, _) => bridge.Shutdown();
    }

    /// `x://run/<id>?k=v` (FR-CMD-014), `x://settings/<path>` (FR-SET-052), `x://import?url=…` (FR-SET-070)
    /// 두 번 누른 압축 파일과 탐색기 메뉴 (FR-ARC-080, 081)는 `[--archive <커맨드>] <경로>`로 온다.
    private void Open(AppActivationArguments a)
    {
        if (a.Data is ILaunchActivatedEventArgs { Arguments: { Length: > 0 } line } && OpenFiles(Words(line))) return;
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
                // Windows는 URL을 연 앱을 알려 주지 않는다.
                bridge.Invoke(path, Query(u), "url:unknown");
                break;
            case "import":
                // 밖에서 온 링크다. 받을지는 코어가 묻고, 받은 뒤에도 미리보기를 거친다.
                if (Query(u).GetValueOrDefault("url") is string { Length: > 0 } source)
                    bridge.Invoke("settings.bundle.import", new Dictionary<string, object?> { ["url"] = source }, "url:unknown");
                break;
            case "settings":
                bridge.Invoke("settings.window.open", new Dictionary<string, object?> { ["path"] = path }, "settings");
                break;
        }
    }

    /// 탐색기 메뉴에서 받는 커맨드. 밖에서 온 명령줄이라 이것 말고는 실행하지 않는다.
    private static readonly string[] FileCommands = ["archive.extract.smart", "archive.browse.open"];

    private bool OpenFiles(List<string> words)
    {
        // 첫 낱말이 이 실행 파일이면 뺀다.
        if (words.Count > 0 && string.Equals(words[0], Environment.ProcessPath, StringComparison.OrdinalIgnoreCase)) words.RemoveAt(0);
        var action = "open";
        if (words is ["--archive", var id, ..])
        {
            if (!FileCommands.Contains(id)) return true;
            action = id;
            words.RemoveRange(0, 2);
        }
        var files = words.Where(w => Path.IsPathFullyQualified(w) && Path.Exists(w)).ToList();
        ArchiveViews.Files(bridge, files, action);
        return files.Count > 0;
    }

    /// 명령줄을 낱말로 나눈다. 경로에는 따옴표가 들어갈 수 없어 따옴표는 묶음으로만 본다.
    private static List<string> Words(string line)
    {
        var all = new List<string>();
        var now = new System.Text.StringBuilder();
        bool quoted = false, any = false;
        foreach (var c in line)
        {
            if (c == '"') (quoted, any) = (!quoted, true);
            else if (char.IsWhiteSpace(c) && !quoted)
            {
                if (any) all.Add(now.ToString());
                now.Clear();
                any = false;
            }
            else
            {
                now.Append(c);
                any = true;
            }
        }
        if (any) all.Add(now.ToString());
        return all;
    }

    private static Dictionary<string, object?> Query(Uri u)
    {
        var args = new Dictionary<string, object?>();
        foreach (var kv in u.Query.TrimStart('?').Split('&', StringSplitOptions.RemoveEmptyEntries))
        {
            var p = kv.Split('=', 2);
            args[Uri.UnescapeDataString(p[0])] = p.Length > 1 ? Uri.UnescapeDataString(p[1].Replace('+', ' ')) : "";
        }
        return args;
    }

    public void Quit()
    {
        layout?.Dispose();
        router.Dispose();
        bridge.Shutdown();
        Exit();
    }

    public void Restart()
    {
        layout?.Dispose();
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
    private readonly CaptureViews capture;
    private readonly ArchiveViews archive;
    private readonly DialogView dialog;
    private readonly CheatsheetView cheatsheet;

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
        capture = new(bridge);
        archive = new(bridge);
        dialog = new(bridge);
        cheatsheet = new(bridge);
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
                case "dialog": dialog.Apply(Vm.Parse<DialogVm>(json)); break;
                case "cheatsheet": cheatsheet.Apply(Vm.Parse<CheatSheetVm>(json)); break;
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
                    if (kind.StartsWith("capture.")) capture.Route(kind, json);
                    else if (kind.StartsWith("archive_")) archive.Route(kind, json);
                    else if (kind.StartsWith("overlay.")) overlay.Route(kind, json);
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
            case "edit_file" when r.Path is { } f: Edit(f); break;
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
                    "microphone" => "ms-settings:privacy-microphone",
                    "camera" => "ms-settings:privacy-webcam",
                    _ => "ms-settings:privacy",
                });
                break;
            case "set_theme":
                Ui.SetTheme(r.Theme switch { "light" => ElementTheme.Light, "dark" => ElementTheme.Dark, _ => ElementTheme.Default });
                break;
            case "quit" or "quit_for_good": app.Quit(); break;
            case "restart": app.Restart(); break;
        }
    }

    /// 줄로 바로 가는 공통 방법이 없어 파일만 연다.
    /// 스크립트를 실행하지 않도록 "열기"가 아니라 "편집"만 쓰고, 편집기가 정해져 있지 않으면 메모장으로 연다.
    private static void Edit(string path)
    {
        var info = new ProcessStartInfo(path) { UseShellExecute = true };
        if (info.Verbs.FirstOrDefault(v => v.Equals("edit", StringComparison.OrdinalIgnoreCase)) is { } verb) info.Verb = verb;
        else
        {
            info = new ProcessStartInfo("notepad.exe") { UseShellExecute = false };
            info.ArgumentList.Add(path);
        }
        try { Process.Start(info); }
        catch (System.ComponentModel.Win32Exception e) { Debug.WriteLine($"X: 편집기를 열지 못함 {e.NativeErrorCode}"); }
    }

    private static void Launch(string url)
    {
        // 실행 파일 경로를 여는 통로가 되지 않게 주소만 연다.
        if (!Uri.TryCreate(url, UriKind.Absolute, out var u) || u.IsFile) return;
        try { Process.Start(new ProcessStartInfo(u.AbsoluteUri) { UseShellExecute = true }); }
        catch (System.ComponentModel.Win32Exception e) { Debug.WriteLine($"X: 주소를 열지 못함 {e.NativeErrorCode}"); }
    }
}

/// 자판 배열이 바뀌면 알린다. 단축키의 물리 키를 다시 계산하게 한다.
/// 배열은 창마다 다르다. 앞에 온 창이 바뀔 때와 셸이 언어 변경을 알릴 때 앞 창의 배열을 본다.
internal sealed class LayoutWatch : NativeWindow
{
    private readonly uint hook = Native.RegisterWindowMessageW("SHELLHOOK");
    private readonly Action changed;
    private nint last = Current();

    public LayoutWatch(Action changed) : base(Native.WS_EX_TOOLWINDOW)
    {
        this.changed = changed;
        Native.RegisterShellHookWindow(Hwnd);
    }

    private static nint Current() => Native.GetKeyboardLayout(Native.GetWindowThreadProcessId(Native.GetForegroundWindow(), 0));

    protected override nint? OnMessage(uint msg, nint w, nint l)
    {
        // HSHELL_WINDOWACTIVATED = 4, HSHELL_LANGUAGE = 8, HSHELL_RUDEAPPACTIVATED = 0x8004
        if (msg != hook || (int)w is not (4 or 8 or 0x8004)) return null;
        var now = Current();
        if (now == 0 || now == last) return 0;
        last = now;
        changed();
        return 0;
    }
}
