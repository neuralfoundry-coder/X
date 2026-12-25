// 자동화 창 (specs/09 §7): 규칙·편집기·프로필·기록·시뮬레이터·갤러리.
// 뷰 모델을 그대로 그리고 `op`을 돌려보낸다. 판단은 코어가 한다.
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Automation;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Controls.Primitives;

namespace XShell;

public sealed class ContextWindow(CoreBridge bridge)
{
    private PlainWindow? window;
    private readonly Slot body = new();
    private string cancel = "";
    private static double S1 => Tokens.Get("space.1");
    private static double S2 => Tokens.Get("space.2");

    /// 고치던 글자는 초점이 버튼으로 옮겨 갈 때 먼저 보내진다 (`Ui.Field`).
    private void Send(string op, string id = "", string key = "", int index = 0, string value = "") =>
        bridge.Settings(new() { ["intent"] = "context", ["op"] = op, ["id"] = id, ["key"] = key, ["index"] = index, ["value"] = value });

    public void Apply(string json)
    {
        var vm = Vm.Parse<ContextVm>(json);
        if (!vm.Visible)
        {
            window?.Conceal();
            return;
        }
        cancel = vm.CancelLabel;
        if (window is null)
        {
            window = new PlainWindow(Tokens.Get("settings.width"), Tokens.Get("settings.height"), () => Send("close"));
            body.HorizontalContentAlignment = HorizontalAlignment.Stretch;
            body.VerticalContentAlignment = VerticalAlignment.Stretch;
            Ui.SetContent(window, body);
        }
        window.Title = vm.Title;
        body.Set(Build(vm));
        // 신호가 바뀔 때마다 다시 그리므로 처음 열 때만 앞으로 가져온다.
        if (!window.Shown) window.Reveal();
    }

    /// 프로필이 정한 값을 바꿀 때의 선택 (FR-CTX-047).
    public void Ask(OverrideVm vm) => XShell.Ask.Show(vm.Title, [vm.Message],
        [.. vm.Choices.Select(c => (c.Label, c.Detail, false)), (vm.CancelLabel, "", false)],
        (i, _) => { if (i >= 0 && i < vm.Choices.Length) Send("override", vm.Choices[i].Id, vm.Key, value: vm.TomlValue); });

    /// 버튼을 누른다. 확인, 이름, 파일 경로가 필요하면 먼저 받는다.
    private void Press(OpVm b)
    {
        if (b.Confirm.Length == 0 && b.Prompt.Length == 0) { Finish(b, ""); return; }
        XShell.Ask.Show(b.Confirm.Length > 0 ? b.Confirm : b.Prompt, [], [(b.Label, "", b.Destructive), (cancel, "", false)],
            (i, text) => { if (i == 0) Finish(b, text); }, b.Prompt.Length > 0 ? b.Prompt : null);
    }

    private async void Finish(OpVm b, string value)
    {
        var path = b.Op switch
        {
            "export_file" => await Pick.Save(window!, "x-automation.toml"),
            "import_file" => await Pick.Open(window!),
            _ => value,
        };
        if (path is not null) Send(b.Op, b.Id, value: path);
    }

    // ── 그리기 ──

    private FrameworkElement Build(ContextVm vm)
    {
        var tabs = Ui.Row(S1);
        foreach (var t in vm.Tabs)
        {
            var b = new ToggleButton { Content = t.Label, IsChecked = t.Id == vm.Tab };
            b.Click += (_, _) => Send("tab", value: t.Id);
            tabs.Children.Add(b);
        }
        var top = Ui.Column(S2, tabs, vm.Banner is { } n ? Ui.Colored(n, "color.status.warning") : null,
            vm.Message is { } m ? Selectable(m) : null, Buttons(vm.Buttons));
        top.Padding = new Thickness(Tokens.Get("space.4"));
        var col = Ui.Column(Tokens.Get("space.3"), vm.Empty is { } e ? Ui.Text(e, opacity: 0.65) : null);
        col.Padding = new Thickness(Tokens.Get("space.4"));
        void Add(FrameworkElement x) => col.Children.Add(x);
        if (vm.Editor is { } ed) Editor(ed, Add);
        else foreach (var r in vm.Rules) Add(Rule(r));
        foreach (var p in vm.Profiles) Add(Profile(p));
        if (vm.Log is { } l) Log(l, Add);
        if (vm.Simulator is { } s) Simulator(s, Add);
        foreach (var t in vm.Gallery) Add(Template(t));

        var root = new Grid();
        root.RowDefinitions.Add(new() { Height = GridLength.Auto });
        root.RowDefinitions.Add(new() { Height = new GridLength(1, GridUnitType.Star) });
        root.RowDefinitions.Add(new() { Height = GridLength.Auto });
        var scroll = new ScrollViewer { Content = col };
        Grid.SetRow(scroll, 1);
        root.Children.Add(top);
        root.Children.Add(scroll);
        if (vm.Editor is { } o)
        {
            // 저장할 수 있는지는 코어가 정한다. 이유는 위에 있다.
            var foot = Ui.Row(S2, Ui.Button(o.CancelLabel, () => Send("ed_cancel")), Ui.Button(o.SaveLabel, () => Send("ed_save")));
            foot.HorizontalAlignment = HorizontalAlignment.Right;
            foot.Padding = new Thickness(Tokens.Get("space.4"));
            Grid.SetRow(foot, 2);
            root.Children.Add(foot);
        }
        return root;
    }

    private static TextBlock Selectable(string s, string type = "body")
    {
        var t = Ui.Text(s, type);
        t.IsTextSelectionEnabled = true;
        return t;
    }

    private StackPanel? Buttons(OpVm[] all)
    {
        if (all.Length == 0) return null;
        var row = Ui.Row(S2);
        foreach (var b in all) row.Children.Add(Ui.Button(b.Label, () => Press(b), b.Destructive));
        return row;
    }

    /// 상태 표시. 색만으로 구분하지 않도록 늘 글자와 함께 쓴다.
    private static StackPanel State(string state, string label)
    {
        var (icon, color) = state switch
        {
            "applied" or "ok" or "true" => ("icon.success", "color.status.ok"),
            "needs_approval" or "signal_unavailable" or "module_off" or "tier_limit" or "loop_paused" or "partial" or "unknown" => ("icon.warning", "color.status.warning"),
            "error" or "failed" => ("icon.error", "color.status.critical"),
            _ => ("", ""),
        };
        return color.Length == 0
            ? Ui.Row(S1, Ui.Text(label, "caption", 0.65))
            : Ui.Row(S1, new FontIcon { Glyph = Icons.Glyph(icon), FontSize = 12, Foreground = Tokens.Brush(color) }, Ui.Colored(label, color));
    }

    private static TextBlock? Error(string? s) => s is null ? null : Ui.Colored(s, "color.status.critical");

    private Border Rule(RuleRowVm r)
    {
        var col = Ui.Column(S1, Ui.Row(S2, Ui.Text(r.Name, bold: true), State(r.State, r.StateLabel)),
            r.Condition.Length > 0 ? Ui.Text(r.Condition) : null);
        foreach (var a in r.Actions) col.Children.Add(Ui.Text($"→ {a}"));
        if (r.Reason is { } why) col.Children.Add(Ui.Colored(why, "color.status.warning"));
        if (r.LastRun.Length > 0) col.Children.Add(Ui.Text(r.LastRun, "caption", 0.65));
        if (Buttons(r.Buttons) is { } bs) col.Children.Add(bs);
        var card = Ui.Card(Ui.Split(col, Ui.Toggle(r.Enabled, r.Name, on => Send("set_rule", r.Id, value: on ? "true" : "false"))));
        AutomationProperties.SetName(card, r.Accessibility);
        return card;
    }

    private Border Profile(ProfileRowVm p)
    {
        var col = Ui.Column(S1, Ui.Row(S2, Ui.Text(p.Name, bold: true), State(p.Active ? "applied" : "idle", p.StateLabel)),
            p.Reason is { } why ? Ui.Text(why, "caption", 0.65) : null);
        foreach (var s in p.Settings) col.Children.Add(Selectable(s, "mono"));
        if (Buttons(p.Buttons) is { } bs) col.Children.Add(bs);
        return Ui.Card(col);
    }

    // ── 편집기 ──

    private static ComboBox Choices(string label, string value, ChoiceVm[] options, Action<string> pick) =>
        Ui.Choice(value, options.Select(o => (o.Id, o.Label)), label, pick);

    /// 값 제안. 고르면 칸에 채운다.
    private static DropDownButton? Suggest(ChoiceVm[] options, string label, Action<string> pick) => options.Length == 0 ? null
        : Ui.Menu(new FontIcon { Glyph = "\uE8FD", FontSize = 12 }, label, options.Select(o => (Label(o), true, false, (Action)(() => pick(o.Id)))));

    private static string Label(ChoiceVm c) => c.Detail.Length > 0 ? $"{c.Label} ({c.Detail})" : c.Label;

    private void Editor(RuleEditorVm ed, Action<FrameworkElement> add)
    {
        add(Ui.Text(ed.Title, "title", bold: true));
        foreach (var e in ed.Errors) add(Ui.Colored(e, "color.status.critical"));
        foreach (var w in ed.Warnings) add(Ui.Colored(w, "color.status.warning"));
        foreach (var c in ed.Conditions) add(Condition(c, ed.Signals));
        if (Buttons([ed.NameLayout]) is { } b) add(b);
        add(Actions(ed.ActionsLabel, "do", ed.Actions, ed));
        if (ed.Exits is { } x) add(Actions(ed.ExitsLabel, "exit", x, ed));
        var fields = Ui.Column(S2);
        foreach (var f in ed.Fields) fields.Children.Add(Field(f.Label, f.Control, f.Value, "", f.Options, f.Error, v => Send("ed_field", key: f.Key, value: v)));
        add(Ui.Card(fields));
    }

    private static StackPanel Field(string label, string control, string value, string placeholder, ChoiceVm[] options, string? error, Action<string> set)
    {
        var name = Ui.Text(label);
        name.Width = Tokens.Get("settings.sidebar.width");
        var row = Ui.Row(S2, name);
        switch (control)
        {
            case "toggle" or "bool": row.Children.Add(Ui.Toggle(value == "true", label, on => set(on ? "true" : "false"))); break;
            case "choice": row.Children.Add(Choices(label, value, options, set)); break;
            default:
                row.Children.Add(Ui.Field(value, label, set, placeholder));
                if (Suggest(options, label, set) is { } s) row.Children.Add(s);
                break;
        }
        if (Error(error) is { } e) row.Children.Add(e);
        return row;
    }

    private Border Condition(ConditionVm vm, ChoiceVm[] signals)
    {
        var head = Ui.Row(S2, Ui.Text(vm.Label, bold: true),
            !vm.AsText && vm.Cards.Length > 1 ? Choices(vm.Label, vm.Join, vm.Joins, v => Send("ed_join", key: vm.Key, value: v)) : null);
        var col = Ui.Column(S2, Ui.Split(head, vm.CanUseCards ? Ui.Button(vm.ToggleLabel, () => Send("ed_toggle_text", key: vm.Key)) : null));
        if (vm.AsText) col.Children.Add(Ui.Field(vm.Text, vm.Label, v => Send("ed_text", key: vm.Key, value: v), mono: true));
        else
        {
            for (var i = 0; i < vm.Cards.Length; i++) col.Children.Add(Card(vm.Key, i, vm.Cards[i], signals));
            col.Children.Add(Ui.Menu(vm.AddLabel, vm.AddLabel,
                signals.Select(s => (Label(s), s.Enabled, false, (Action)(() => Send("ed_add_card", key: vm.Key, value: s.Id))))));
        }
        if (Error(vm.Error) is { } e) col.Children.Add(e);
        return Ui.Card(col);
    }

    private StackPanel Card(string key, int i, CardVm c, ChoiceVm[] signals)
    {
        void Value(string v) => Send("ed_card_value", key: key, index: i, value: v);
        var not = new ToggleButton { Content = c.NegateLabel, IsChecked = c.Negated };
        not.Click += (_, _) => Send("ed_card_negate", key: key, index: i);
        var row = Ui.Row(S2, not, Choices(c.SignalLabel, c.Signal, signals, v => Send("ed_card_signal", key: key, index: i, value: v)),
            c.Ops.Length > 0 ? Choices(c.SignalLabel, c.Op, c.Ops, v => Send("ed_card_op", key: key, index: i, value: v)) : null,
            c.HasValue ? Ui.Field(c.Value, c.SignalLabel, Value) : null,
            c.HasValue ? Suggest(c.Suggestions, c.SignalLabel, Value) : null,
            Ui.IconButton("\uE738", $"− {c.SignalLabel}", () => Send("ed_remove_card", key: key, index: i)));
        return Ui.Column(S1, row, c.Current.Length > 0 ? Ui.Text(c.Current, "caption", 0.65) : null);
    }

    private Border Actions(string title, string key, ActionEditVm[] actions, RuleEditorVm ed)
    {
        var col = Ui.Column(Tokens.Get("space.3"), Ui.Text(title, bold: true));
        for (var n = 0; n < actions.Length; n++)
        {
            var (i, a) = (n, actions[n]);
            var up = Ui.IconButton("\uE70E", $"↑ {a.Title}", () => Send("ed_move_action", key: key, index: i, value: "up"));
            var down = Ui.IconButton("\uE70D", $"↓ {a.Title}", () => Send("ed_move_action", key: key, index: i, value: "down"));
            (up.IsEnabled, down.IsEnabled) = (i > 0, i < actions.Length - 1);
            var tools = Ui.Row(S1, a.Exits.Length > 0 ? Choices(a.Title, a.OnExit, a.Exits, v => Send("ed_action_exit", key: key, index: i, value: v)) : null,
                up, down, Ui.IconButton("\uE738", $"− {a.Title}", () => Send("ed_remove_action", key: key, index: i)));
            var one = Ui.Column(S1, Ui.Split(Ui.Text($"{i + 1}. {a.Title}"), tools), Error(a.Reason));
            foreach (var g in a.Args)
                one.Children.Add(Field(g.Required ? $"{g.Label} *" : g.Label, g.Control, g.Value, g.Placeholder, g.Options, g.Error,
                    v => Send("ed_action_arg", g.Name, key, i, v)));
            foreach (var t in a.Notes) one.Children.Add(Ui.Text(t, "caption", 0.65));
            col.Children.Add(one);
        }
        col.Children.Add(Ui.Menu(ed.AddActionLabel, ed.AddActionLabel,
            ed.Commands.Select(c => (c.Label, true, false, (Action)(() => Send("ed_add_action", key: key, value: c.Id))))));
        return Ui.Card(col);
    }

    // ── 기록, 시뮬레이터, 갤러리 ──

    private void Log(RuleLogVm vm, Action<FrameworkElement> add)
    {
        add(Ui.Row(S2, Choices("", vm.Rule, vm.Rules, v => Send("log_rule", value: v)), Choices("", vm.Event, vm.Events, v => Send("log_event", value: v))));
        foreach (var i in vm.Items)
        {
            var details = Ui.Column(S1);
            foreach (var d in i.Details) details.Children.Add(Selectable(d));
            add(new Expander
            {
                Header = Ui.Row(S2, Ui.Text(i.Time, "caption", 0.65), Ui.Text(i.Title), State(i.Status, i.Summary)),
                Content = details, HorizontalAlignment = HorizontalAlignment.Stretch, HorizontalContentAlignment = HorizontalAlignment.Left,
            });
        }
    }

    private void Simulator(SimulatorVm vm, Action<FrameworkElement> add)
    {
        var rows = Ui.Column(S2);
        foreach (var s in vm.Signals)
        {
            void Set(string v) => Send("sim_value", s.Id, value: v);
            rows.Children.Add(Ui.Split(
                Ui.Column(0, Ui.Row(S2, Ui.Text(s.Label, bold: s.IsVirtual), Ui.Text(s.Current, opacity: s.Available ? 1 : 0.65)), Ui.Text(s.Id, "caption", 0.5)),
                Ui.Row(S1, Ui.Field(s.Value, s.Label, Set), Suggest(s.Options, s.Label, Set))));
        }
        add(Ui.Card(rows));
        foreach (var r in vm.Rules)
        {
            var col = Ui.Column(S1, Ui.Split(Ui.Row(S2, Ui.Text(r.Name, bold: true), State(r.Result, r.ResultLabel)), Ui.Text(r.Outcome, bold: r.Runs)));
            foreach (var p in r.Parts)
            {
                var part = Ui.Row(S2, Ui.Text(p.Text, "mono"), State(p.Result, p.ResultLabel), Ui.Text(p.Current, "caption", 0.65));
                part.Margin = new Thickness(p.Depth * Tokens.Get("space.4"), 0, 0, 0);
                col.Children.Add(part);
            }
            add(Ui.Card(col));
        }
    }

    private Border Template(TemplateVm t)
    {
        var col = Ui.Column(S2, Ui.Text(t.Title, bold: true), Ui.Text(t.Description, opacity: 0.65));
        foreach (var f in t.Slots) col.Children.Add(Field(f.Label, f.Control, f.Value, "", f.Options, f.Error, v => Send("fill", key: f.Key, value: v)));
        if (t.Reason is { } why) col.Children.Add(Ui.Colored(why, "color.status.warning"));
        col.Children.Add(Ui.Button(t.AddLabel, () => Send("add_template", t.Id), enabled: t.Enabled));
        return Ui.Card(col);
    }
}
