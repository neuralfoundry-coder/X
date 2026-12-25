// 압축 모듈이 묻는 창, 폴더 고르기, 작업 진행 창, 밖에서 들어오는 파일 (specs/04 §7, FR-ARC-080–082).
// 칸과 버튼은 코어가 준 대로 그리고, 누른 버튼과 값을 돌려주기만 한다.
using System.Diagnostics;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Automation;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Input;
using Windows.ApplicationModel.DataTransfer;
using Windows.ApplicationModel.DataTransfer.DragDrop;
using Windows.System;

namespace XShell;

public sealed class ArchiveViews(CoreBridge bridge)
{
    private readonly Dictionary<ulong, ArchiveDialog> dialogs = [];
    private readonly Dictionary<ulong, ArchiveBrowser> browsers = [];
    private readonly Dictionary<ulong, TaskCompletionSource<bool>> promises = [];
    private readonly ArchiveJobs jobs = new(bridge);
    private ulong lastToken;

    public void Route(string kind, string json)
    {
        switch (kind)
        {
            case "archive_dialog": Apply(Vm.Parse<ArchiveDialogVm>(json)); break;
            case "archive_pick": Pick_(Vm.Parse<ArchivePickVm>(json)); break;
            case "archive_jobs": jobs.Apply(Vm.Parse<ArchiveJobsVm>(json)); break;
            case "archive_browser": Apply(Vm.Parse<ArchiveBrowserVm>(json)); break;
            case "archive_promise":
                var p = Vm.Parse<ArchivePromiseVm>(json);
                if (promises.Remove(p.Token, out var t)) t.TrySetResult(p.Ok);
                break;
            default: Debug.WriteLine($"X: 알 수 없는 뷰 {kind}"); break;
        }
    }

    /// 두 번 누른 파일(`open`), 끌어다 놓은 파일(`drop`), 탐색기 메뉴의 커맨드. 무엇을 할지는 코어가 정한다.
    public static void Files(CoreBridge bridge, IReadOnlyCollection<string> paths, string action, bool option = false)
    {
        if (paths.Count > 0)
            bridge.Module("archive", "files", new Dictionary<string, object?> { ["paths"] = paths, ["action"] = action, ["option"] = option });
    }

    /// 파일을 받는 자리로 만든다. Alt를 누른 채 놓으면 다른 동작이다.
    public static void Accept(UIElement on, CoreBridge bridge)
    {
        on.AllowDrop = true;
        on.DragOver += (_, e) => { if (e.DataView.Contains(StandardDataFormats.StorageItems)) e.AcceptedOperation = DataPackageOperation.Copy; };
        on.Drop += async (_, e) =>
        {
            if (!e.DataView.Contains(StandardDataFormats.StorageItems)) return;
            var alt = e.Modifiers.HasFlag(DragDropModifiers.Alt);
            var wait = e.GetDeferral();
            try
            {
                var items = await e.DataView.GetStorageItemsAsync();
                Files(bridge, items.Select(i => i.Path).Where(p => p.Length > 0).ToList(), "drop", alt);
            }
            finally { wait.Complete(); }
        };
    }

    /// 끌어낸 항목을 `dest`에 풀고 끝나기를 기다린다.
    public Task<bool> Promise(ulong browser, string path, string dest)
    {
        var done = new TaskCompletionSource<bool>(TaskCreationOptions.RunContinuationsAsynchronously);
        promises[++lastToken] = done;
        bridge.Module("archive", "browser", new Dictionary<string, object?>
        {
            ["id"] = browser, ["intent"] = "promise", ["token"] = lastToken, ["path"] = path, ["dest"] = dest,
        });
        return done.Task;
    }

    private void Apply(ArchiveDialogVm vm)
    {
        if (!vm.Visible)
        {
            if (dialogs.Remove(vm.Id, out var old)) old.Dismiss();
            return;
        }
        if (!dialogs.TryGetValue(vm.Id, out var d)) dialogs[vm.Id] = d = new ArchiveDialog(bridge, vm.Id);
        d.Apply(vm);
    }

    private void Apply(ArchiveBrowserVm vm)
    {
        if (!vm.Visible)
        {
            if (browsers.Remove(vm.Id, out var old)) old.Dismiss();
            return;
        }
        if (!browsers.TryGetValue(vm.Id, out var b)) browsers[vm.Id] = b = new ArchiveBrowser(bridge, this, vm.Id);
        b.Apply(vm);
    }

    // ── 폴더·파일 고르기 (FR-ARC-012) ──

    private void Pick_(ArchivePickVm vm)
    {
        if (vm.Recent.Length == 0)
        {
            Browse(vm);
            return;
        }
        // 시스템 창에는 목록을 붙일 수 없어 최근 위치를 먼저 보인다.
        var rows = vm.Recent.Select(p => (p, "", false)).Append((Strings.Browse, "", false)).ToList();
        Ask.Show(vm.Title, [vm.RecentLabel], rows, (i, _) =>
        {
            if (i == vm.Recent.Length) Browse(vm);
            else Reply(vm.Id, i < 0 ? [] : [vm.Recent[i]]);
        });
    }

    private void Reply(ulong id, IReadOnlyList<string> paths) =>
        bridge.Module("archive", "pick", new Dictionary<string, object?> { ["id"] = id, ["paths"] = paths });

    private async void Browse(ArchivePickVm vm)
    {
        IReadOnlyList<string> paths = [];
        // 고르기 창은 주인 창이 필요하다. 보이지 않는 창을 잠깐 쓴다.
        var owner = new Window();
        try
        {
            var start = Directory.Exists(vm.Start) ? vm.Start : "";
            if (vm.Folder)
            {
                var p = new Microsoft.Windows.Storage.Pickers.FolderPicker(owner.AppWindow.Id) { Title = vm.Title, CommitButtonText = vm.Button };
                if (start.Length > 0) p.SuggestedStartFolder = start;
                if (await p.PickSingleFolderAsync() is { } r) paths = [r.Path];
            }
            else
            {
                // Windows의 고르기 창은 파일과 폴더를 함께 고르지 못한다. 폴더는 끌어다 놓거나 탐색기 메뉴로 압축한다.
                var p = new Microsoft.Windows.Storage.Pickers.FileOpenPicker(owner.AppWindow.Id) { Title = vm.Title, CommitButtonText = vm.Button };
                p.FileTypeFilter.Add("*");
                if (start.Length > 0) p.SuggestedStartFolder = start;
                paths = (await p.PickMultipleFilesAsync()).Select(r => r.Path).ToList();
            }
        }
        catch (System.Runtime.InteropServices.COMException e) { Debug.WriteLine($"X: 고르기 창을 열지 못함 0x{e.HResult:X8}"); }
        finally
        {
            owner.Close();
            // 답이 없으면 작업이 끝없이 기다린다.
            Reply(vm.Id, paths);
        }
    }
}

/// 묻는 창 하나 (암호, 한도, 충돌, 인코딩, 압축 옵션 …).
internal sealed class ArchiveDialog
{
    private readonly CoreBridge bridge;
    private readonly ulong id;
    private readonly PlainWindow window;
    private readonly Dictionary<string, string> values = [];
    private readonly TextBlock message = Ui.Text(""), error = Ui.Colored("", "color.status.critical");
    private ArchiveDialogVm? vm;
    private bool building;

    public ArchiveDialog(CoreBridge bridge, ulong id)
    {
        (this.bridge, this.id) = (bridge, id);
        window = new PlainWindow(Tokens.Get("archive.dialog.width"), Tokens.Get("archive.jobs.height"), () =>
        {
            // 닫기 단추는 취소와 같다. 값은 돌려주지 않는다.
            if (vm?.Buttons.FirstOrDefault(b => b.Cancel) is { } c) Send(c.Id, []);
        });
    }

    public void Dismiss()
    {
        vm = null;
        // 입력한 암호를 들고 있지 않는다.
        values.Clear();
        window.Content = null;
        window.Discard();
    }

    private void Send(string button, Dictionary<string, string> v) => bridge.Module("archive", "dialog",
        new Dictionary<string, object?> { ["id"] = id, ["button"] = button, ["values"] = v });

    private void Set(ArchiveFieldVm f, string v)
    {
        if (building || values.GetValueOrDefault(f.Id) == v) return;
        values[f.Id] = v;
        if (f.Live) Send("", values);
    }

    public void Apply(ArchiveDialogVm next)
    {
        // 칸과 값이 그대로면 글만 바꿔, 입력하던 자리를 잃지 않는다.
        var same = vm is not null && Same(vm, next);
        vm = next;
        window.Title = next.Title;
        message.Text = next.Message;
        message.Visibility = next.Message.Length > 0 ? Visibility.Visible : Visibility.Collapsed;
        error.Text = next.Error;
        error.Visibility = next.Error.Length > 0 ? Visibility.Visible : Visibility.Collapsed;
        if (!same) Build(next);
        if (window.Content is FrameworkElement c) window.Fit(c, Tokens.Get("archive.dialog.width"), Tokens.Get("dialog.max_height"));
        if (!window.Shown) window.Reveal();
        if (next.Error.Length > 0) Ui.Announce(error, next.Error);
    }

    private bool Same(ArchiveDialogVm a, ArchiveDialogVm b) =>
        a.Buttons.SequenceEqual(b.Buttons) && a.Fields.Length == b.Fields.Length && a.Fields.Zip(b.Fields).All(p =>
            p.First.Id == p.Second.Id && p.First.Kind == p.Second.Kind && p.First.Label == p.Second.Label
            && (p.Second.Kind == "secure" || values.GetValueOrDefault(p.Second.Id) == p.Second.Value)
            && p.First.Options.Length == p.Second.Options.Length
            && p.First.Options.Zip(p.Second.Options).All(o => o.First.Value == o.Second.Value && o.First.Label == o.Second.Label
                && o.First.Detail.SequenceEqual(o.Second.Detail)));

    private void Build(ArchiveDialogVm v)
    {
        building = true;
        // 암호는 코어가 되돌려 보내지 않는다. 입력하던 것을 그대로 둔다.
        var typed = v.Fields.Where(f => f.Kind == "secure").ToDictionary(f => f.Id, f => values.GetValueOrDefault(f.Id, ""));
        values.Clear();
        foreach (var f in v.Fields) values[f.Id] = typed.GetValueOrDefault(f.Id, f.Value);

        var fields = Ui.Column(Tokens.Get("space.3"));
        Control? first = null;
        foreach (var f in v.Fields)
        {
            var e = Field(f);
            fields.Children.Add(e);
            if (f.Kind is "secure" or "text") first ??= e as Control;
        }
        // 예전 창의 나무에서 먼저 떼어 낸다.
        foreach (var t in new[] { message, error }) (t.Parent as Panel)?.Children.Remove(t);
        var col = Ui.Column(Tokens.Get("space.3"), message, fields, error, DialogButtons.Make(
            v.Buttons.Select(b => new DialogButtonVm { Id = b.Id, Label = b.Label, Style = b.Default ? "primary" : b.Cancel ? "cancel" : "", Enabled = true }).ToArray(),
            b => Send(b, values)));
        col.Padding = new Thickness(Tokens.Get("space.6"));
        Ui.SetContent(window, new ScrollViewer { Content = col });
        building = false;
        if (first is not null) first.Loaded += (s, _) => ((Control)s).Focus(FocusState.Programmatic);
    }

    private FrameworkElement Field(ArchiveFieldVm f)
    {
        var now = values[f.Id];
        switch (f.Kind)
        {
            case "secure":
                var pw = new PasswordBox { Header = f.Label, Password = now };
                pw.PasswordChanged += (_, _) => Set(f, pw.Password);
                return pw;
            case "text":
                var text = new TextBox { Header = f.Label, Text = now };
                text.TextChanged += (_, _) => Set(f, text.Text);
                return text;
            case "toggle":
                var check = new CheckBox { Content = f.Label, IsChecked = now == "true" };
                check.Click += (_, _) => Set(f, check.IsChecked == true ? "true" : "false");
                return check;
            case "choice":
                return Ui.Split(Ui.Text(f.Label), Ui.Choice(now, f.Options.Select(o => (o.Value, o.Label)), f.Label, o => Set(f, o)));
            case "radio":
                var group = new RadioButtons { Header = f.Label };
                foreach (var o in f.Options)
                {
                    var c = Ui.Column(0, Ui.Text(o.Label));
                    foreach (var d in o.Detail) c.Children.Add(Ui.Text(d, "caption", 0.65, wrap: false));
                    var b = new RadioButton { Content = c, Tag = o.Value };
                    AutomationProperties.SetName(b, string.Join(", ", o.Detail.Prepend(o.Label)));
                    group.Items.Add(b);
                }
                group.SelectedIndex = Array.FindIndex(f.Options, o => o.Value == now);
                group.SelectionChanged += (_, _) => { if (group.SelectedItem is RadioButton { Tag: string s }) Set(f, s); };
                return group;
            default:
                return f.Label.Length == 0 ? Ui.Text(f.Value, "caption", 0.65) : Ui.Split(Ui.Text(f.Label), Ui.Text(f.Value, opacity: 0.65, wrap: false));
        }
    }
}

/// 작업 진행 창 (FR-ARC-060).
internal sealed class ArchiveJobs(CoreBridge bridge)
{
    private PlainWindow? window;
    private readonly Slot body = new();
    /// 펼쳐 둔 결과 목록. 진행률이 올 때마다 접히지 않게 한다.
    private readonly HashSet<string> open = [];

    public void Apply(ArchiveJobsVm vm)
    {
        if (window is null && !vm.Show) return;
        if (window is null)
        {
            body.HorizontalContentAlignment = HorizontalAlignment.Stretch;
            window = new PlainWindow(Tokens.Get("archive.jobs.width"), Tokens.Get("archive.jobs.height"),
                () => bridge.Module("archive", "jobs", new Dictionary<string, object?> { ["intent"] = "closed" }));
            Ui.SetContent(window, body);
        }
        window.Title = vm.Title;
        open.IntersectWith(vm.Jobs.Select(j => j.Id));
        if (window.Shown || vm.Show) body.Set(Content(vm));
        // 저절로 뜰 수도 있으므로 다른 앱의 입력을 가로채지 않는다.
        if (vm.Show && !window.Shown) window.Reveal(activate: false);
    }

    private ScrollViewer Content(ArchiveJobsVm vm)
    {
        var col = Ui.Column(Tokens.Get("space.3"));
        col.Padding = new Thickness(Tokens.Get("space.4"));
        if (vm.Jobs.Length == 0) col.Children.Add(Ui.Text(vm.Empty, opacity: 0.65));
        foreach (var j in vm.Jobs)
        {
            var text = Ui.Column(Tokens.Get("space.1"), Ui.Text(j.Title, wrap: false));
            if (j.Running)
            {
                var bar = new ProgressBar { IsIndeterminate = j.Fraction is null, Value = (j.Fraction ?? 0) * 100 };
                AutomationProperties.SetName(bar, j.Title);
                text.Children.Add(bar);
            }
            text.Children.Add(Ui.Text(j.Detail, "caption", 0.65));
            if (j.Notes.Length > 0)
            {
                var notes = Ui.Text(string.Join("\n", j.Notes), "caption");
                notes.IsTextSelectionEnabled = true;
                var x = new Expander { Header = j.Notes.Length.ToString(), Content = notes, IsExpanded = open.Contains(j.Id), HorizontalAlignment = HorizontalAlignment.Stretch };
                AutomationProperties.SetName(x, $"{j.Title}, {j.Notes.Length}");
                x.Expanding += (_, _) => open.Add(j.Id);
                x.Collapsed += (_, _) => open.Remove(j.Id);
                text.Children.Add(x);
            }
            var buttons = Ui.Row(Tokens.Get("space.1"));
            foreach (var a in j.Buttons) buttons.Children.Add(Ui.Button(a.Label, () => bridge.Invoke(a.Command, a.ArgsJson, "panel")));
            var row = Ui.Split(text, buttons);
            row.ColumnDefinitions.Insert(0, new() { Width = GridLength.Auto });
            Grid.SetColumn(text, 1);
            Grid.SetColumn(buttons, 2);
            row.Children.Add(Icons.Element(j.Icon, 22));
            col.Children.Add(Ui.Card(row));
        }
        return new ScrollViewer { Content = col };
    }
}
