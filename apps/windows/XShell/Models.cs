// 코어 뷰 모델의 거울 (x-viewmodel). 셸은 이것을 그대로 그린다. 열거형은 문자열로 받는다.
using System.Text.Json;
using System.Text.Json.Serialization;

namespace XShell;

public static class Vm
{
    private static readonly JsonSerializerOptions Options = new()
    {
        PropertyNamingPolicy = JsonNamingPolicy.SnakeCaseLower,
        Converters = { new Bytes() },
    };

    public static T Parse<T>(string json) => JsonSerializer.Deserialize<T>(json, Options) ?? throw new JsonException();

    /// Rust는 바이트열을 숫자 배열로 보낸다.
    private sealed class Bytes : JsonConverter<byte[]>
    {
        public override byte[] Read(ref Utf8JsonReader r, Type t, JsonSerializerOptions o)
        {
            if (r.TokenType != JsonTokenType.StartArray) throw new JsonException();
            var v = new List<byte>();
            while (r.Read() && r.TokenType != JsonTokenType.EndArray) v.Add(r.GetByte());
            return [.. v];
        }

        public override void Write(Utf8JsonWriter w, byte[] v, JsonSerializerOptions o) => throw new NotSupportedException();
    }
}

// ── lib.rs ──

public sealed record HudVm
{
    public string Kind { get; init; } = "";
    public string Icon { get; init; } = "";
    public string Text { get; init; } = "";
    public ActionVm? Action { get; init; }
    public ActionVm? Secondary { get; init; }
    public int DurationMs { get; init; }
    public float? Progress { get; init; }
}

public sealed record ActionVm
{
    public string Label { get; init; } = "";
    public string Command { get; init; } = "";
    public string ArgsJson { get; init; } = "";
}

public sealed record RowVm
{
    public string Id { get; init; } = "";
    public string Icon { get; init; } = "";
    public string Title { get; init; } = "";
    public string Subtitle { get; init; } = "";
    public string Source { get; init; } = "";
    public string Shortcut { get; init; } = "";
    public string Badge { get; init; } = "";
    public string? DisabledReason { get; init; }
    public int[][] Highlight { get; init; } = [];
}

public sealed record SectionVm
{
    public string Title { get; init; } = "";
    public RowVm[] Rows { get; init; } = [];
}

public sealed record PreviewVm
{
    public string Title { get; init; } = "";
    public string Body { get; init; } = "";
    public byte[]? ImagePng { get; init; }
    public string[][] Meta { get; init; } = [];
    /// 셸이 OS 섬네일로 그릴 파일 (FR-LAU-009).
    public string? ThumbnailPath { get; init; }
    /// `#RRGGBB[AA]`
    public string? Swatch { get; init; }
}

public sealed record HintVm
{
    public string Keys { get; init; } = "";
    public string Label { get; init; } = "";
}

public sealed record PaletteVm
{
    public ulong Generation { get; init; }
    public bool Visible { get; init; }
    public string Query { get; init; } = "";
    public string Placeholder { get; init; } = "";
    public PaletteMode Mode { get; init; } = new();
    public SectionVm[] Sections { get; init; } = [];
    public int Selected { get; init; }
    public int Total { get; init; }
    public PreviewVm? Preview { get; init; }
    public HintVm[] Footer { get; init; } = [];
    public string? Message { get; init; }
    public RowVm[]? Actions { get; init; }
    public bool KeepOnBlur { get; init; }
    public bool OnPointerDisplay { get; init; }
    /// 닫으면서 다른 창이 앞으로 온다. 이전 창으로 포커스를 돌리지 않는다.
    public bool Handoff { get; init; }
}

public sealed record StatusItemVm
{
    public string Id { get; init; } = "";
    public string Style { get; init; } = "";
    public string Icon { get; init; } = "";
    public string Text { get; init; } = "";
    public string Text2 { get; init; } = "";
    public float? Fraction { get; init; }
    public float[] Series { get; init; } = [];
    public string Level { get; init; } = "";
    public string Tooltip { get; init; } = "";
    public string Command { get; init; } = "";
    public string ArgsJson { get; init; } = "";
}

public sealed record StatusItemsVm
{
    public StatusItemVm[] Items { get; init; } = [];
    public string MainIcon { get; init; } = "";
    public string MainBadge { get; init; } = "";
    public bool MainVisible { get; init; }
    public Dictionary<string, string> Labels { get; init; } = [];
}

public sealed record TileVm
{
    public string Id { get; init; } = "";
    public string Title { get; init; } = "";
    public string Subtitle { get; init; } = "";
    public string Icon { get; init; } = "";
    public string State { get; init; } = "";
    public string Command { get; init; } = "";
    public string ArgsJson { get; init; } = "";
    public int Cols { get; init; }
    public int Rows { get; init; }
}

public sealed record PanelVm
{
    public bool Visible { get; init; }
    public TileVm[] Tiles { get; init; } = [];
    public string Automation { get; init; } = "";
    public string Query { get; init; } = "";
    public string Placeholder { get; init; } = "";
    public RowVm[] Results { get; init; } = [];
    public string? Empty { get; init; }
    public string[][] Available { get; init; } = [];
    public bool AsWindow { get; init; }
    public string? FocusTile { get; init; }
    public Dictionary<string, string> Labels { get; init; } = [];
}

public sealed record SettingRowVm
{
    public string Key { get; init; } = "";
    public string Label { get; init; } = "";
    public string Description { get; init; } = "";
    public ControlVm Control { get; init; } = new();
    public bool Modified { get; init; }
    public string Source { get; init; } = "";
    public bool ShowKey { get; init; }
    public string? DisabledReason { get; init; }
    public bool Pro { get; init; }
    public bool? Local { get; init; }
    public string? Base { get; init; }
    public string? Error { get; init; }
}

public sealed record SettingSectionVm
{
    public string Title { get; init; } = "";
    public SettingRowVm[] Rows { get; init; } = [];
}

public sealed record NavItemVm
{
    public string Id { get; init; } = "";
    public string Title { get; init; } = "";
    public string Icon { get; init; } = "";
    public string Badge { get; init; } = "";
    public bool GroupStart { get; init; }
}

public sealed record AvailabilityVm
{
    public string Status { get; init; } = "";
    public string Reason { get; init; } = "";
    public string? RemedyLabel { get; init; }
    public string? RemedyCommand { get; init; }
    public string RemedyArgs { get; init; } = "";
}

public sealed record SettingsPageVm
{
    public string Id { get; init; } = "";
    public string Title { get; init; } = "";
    public bool? ModuleEnabled { get; init; }
    public string Usage { get; init; } = "";
    public SettingSectionVm[] Sections { get; init; } = [];
    public AvailabilityVm[] Availability { get; init; } = [];
    public string[] Errors { get; init; } = [];
    public string Summary { get; init; } = "";
    public string? Highlight { get; init; }
    public string Link { get; init; } = "";
}

public sealed record SettingsVm
{
    public bool Visible { get; init; }
    public NavItemVm[] Nav { get; init; } = [];
    public SettingsPageVm Page { get; init; } = new();
    public string Search { get; init; } = "";
    public RowVm[] SearchResults { get; init; } = [];
    public Dictionary<string, string> Labels { get; init; } = [];
}

public sealed record SafeModeModuleVm
{
    public string Id { get; init; } = "";
    public string Title { get; init; } = "";
    public bool Suspect { get; init; }
    public bool Enabled { get; init; }
}

public sealed record SafeModeVm
{
    public bool Visible { get; init; }
    public string Title { get; init; } = "";
    public string Reason { get; init; } = "";
    public string[] Reverted { get; init; } = [];
    public SafeModeModuleVm[] Modules { get; init; } = [];
    public string RevertedLabel { get; init; } = "";
    public string SuspectLabel { get; init; } = "";
    public string? Note { get; init; }
    public DialogButtonVm[] Buttons { get; init; } = [];
}

// ── context.rs ──

public sealed record ChoiceVm
{
    public string Id { get; init; } = "";
    public string Label { get; init; } = "";
    public string Detail { get; init; } = "";
    public bool Enabled { get; init; }
}

public sealed record OpVm
{
    public string Label { get; init; } = "";
    public string Op { get; init; } = "";
    public string Id { get; init; } = "";
    public bool Destructive { get; init; }
    public string Confirm { get; init; } = "";
    public string Prompt { get; init; } = "";
}

public sealed record ContextVm
{
    public bool Visible { get; init; }
    public string Title { get; init; } = "";
    public ChoiceVm[] Tabs { get; init; } = [];
    public string Tab { get; init; } = "";
    public string? Banner { get; init; }
    public string? Message { get; init; }
    public OpVm[] Buttons { get; init; } = [];
    public string CancelLabel { get; init; } = "";
    public string? Empty { get; init; }
    public RuleRowVm[] Rules { get; init; } = [];
    public ProfileRowVm[] Profiles { get; init; } = [];
    public RuleEditorVm? Editor { get; init; }
    public RuleLogVm? Log { get; init; }
    public SimulatorVm? Simulator { get; init; }
    public TemplateVm[] Gallery { get; init; } = [];
}

public sealed record RuleRowVm
{
    public string Id { get; init; } = "";
    public string Name { get; init; } = "";
    public string Kind { get; init; } = "";
    public string State { get; init; } = "";
    public string StateLabel { get; init; } = "";
    public string? Reason { get; init; }
    public bool Enabled { get; init; }
    public string Condition { get; init; } = "";
    public string[] Actions { get; init; } = [];
    public string LastRun { get; init; } = "";
    public OpVm[] Buttons { get; init; } = [];
    public string Accessibility { get; init; } = "";
}

public sealed record ProfileRowVm
{
    public string Id { get; init; } = "";
    public string Name { get; init; } = "";
    public bool Active { get; init; }
    public string StateLabel { get; init; } = "";
    public string? Reason { get; init; }
    public string[] Settings { get; init; } = [];
    public OpVm[] Buttons { get; init; } = [];
}

public sealed record ConditionVm
{
    public string Key { get; init; } = "";
    public string Label { get; init; } = "";
    public string Text { get; init; } = "";
    public bool AsText { get; init; }
    public bool CanUseCards { get; init; }
    public string ToggleLabel { get; init; } = "";
    public string Join { get; init; } = "";
    public ChoiceVm[] Joins { get; init; } = [];
    public CardVm[] Cards { get; init; } = [];
    public string AddLabel { get; init; } = "";
    public string? Error { get; init; }
}

public sealed record CardVm
{
    public string Signal { get; init; } = "";
    public string SignalLabel { get; init; } = "";
    public string Current { get; init; } = "";
    public string Op { get; init; } = "";
    public ChoiceVm[] Ops { get; init; } = [];
    public string Value { get; init; } = "";
    public bool HasValue { get; init; }
    public ChoiceVm[] Suggestions { get; init; } = [];
    public bool Negated { get; init; }
    public string NegateLabel { get; init; } = "";
}

public sealed record ActionEditVm
{
    public string Run { get; init; } = "";
    public string Title { get; init; } = "";
    public string? Reason { get; init; }
    public ArgEditVm[] Args { get; init; } = [];
    public string OnExit { get; init; } = "";
    public ChoiceVm[] Exits { get; init; } = [];
    public string[] Notes { get; init; } = [];
}

public sealed record ArgEditVm
{
    public string Name { get; init; } = "";
    public string Label { get; init; } = "";
    public string Control { get; init; } = "";
    public string Value { get; init; } = "";
    public string Placeholder { get; init; } = "";
    public ChoiceVm[] Options { get; init; } = [];
    public bool Required { get; init; }
    public string? Error { get; init; }
}

public sealed record FieldVm
{
    public string Key { get; init; } = "";
    public string Label { get; init; } = "";
    public string Control { get; init; } = "";
    public string Value { get; init; } = "";
    public ChoiceVm[] Options { get; init; } = [];
    public string? Error { get; init; }
}

public sealed record RuleEditorVm
{
    public string Title { get; init; } = "";
    public FieldVm[] Fields { get; init; } = [];
    public ConditionVm[] Conditions { get; init; } = [];
    public string ActionsLabel { get; init; } = "";
    public ActionEditVm[] Actions { get; init; } = [];
    public string ExitsLabel { get; init; } = "";
    public ActionEditVm[]? Exits { get; init; }
    public ChoiceVm[] Signals { get; init; } = [];
    public ChoiceVm[] Commands { get; init; } = [];
    public string AddActionLabel { get; init; } = "";
    public OpVm NameLayout { get; init; } = new();
    public string[] Warnings { get; init; } = [];
    public string[] Errors { get; init; } = [];
    public bool CanSave { get; init; }
    public string SaveLabel { get; init; } = "";
    public string CancelLabel { get; init; } = "";
}

public sealed record RuleLogVm
{
    public string Rule { get; init; } = "";
    public ChoiceVm[] Rules { get; init; } = [];
    public string Event { get; init; } = "";
    public ChoiceVm[] Events { get; init; } = [];
    public LogItemVm[] Items { get; init; } = [];
}

public sealed record LogItemVm
{
    public string Id { get; init; } = "";
    public string Time { get; init; } = "";
    public string Title { get; init; } = "";
    public string Status { get; init; } = "";
    public string Summary { get; init; } = "";
    public string[] Details { get; init; } = [];
}

public sealed record SimulatorVm
{
    public SimSignalVm[] Signals { get; init; } = [];
    public SimRuleVm[] Rules { get; init; } = [];
}

public sealed record SimSignalVm
{
    public string Id { get; init; } = "";
    public string Label { get; init; } = "";
    public string Current { get; init; } = "";
    public bool Available { get; init; }
    public string Value { get; init; } = "";
    public bool IsVirtual { get; init; }
    public ChoiceVm[] Options { get; init; } = [];
}

public sealed record SimRuleVm
{
    public string Id { get; init; } = "";
    public string Name { get; init; } = "";
    public string Result { get; init; } = "";
    public string ResultLabel { get; init; } = "";
    public string Outcome { get; init; } = "";
    public bool Runs { get; init; }
    public SimPartVm[] Parts { get; init; } = [];
}

public sealed record SimPartVm
{
    public int Depth { get; init; }
    public string Text { get; init; } = "";
    public string Result { get; init; } = "";
    public string ResultLabel { get; init; } = "";
    public string Current { get; init; } = "";
}

public sealed record TemplateVm
{
    public string Id { get; init; } = "";
    public string Title { get; init; } = "";
    public string Description { get; init; } = "";
    public bool Enabled { get; init; }
    public string? Reason { get; init; }
    public FieldVm[] Slots { get; init; } = [];
    public string AddLabel { get; init; } = "";
}

public sealed record OverrideVm
{
    public string Title { get; init; } = "";
    public string Message { get; init; } = "";
    public string Key { get; init; } = "";
    public string TomlValue { get; init; } = "";
    public ChoiceVm[] Choices { get; init; } = [];
    public string CancelLabel { get; init; } = "";
}

// ── overlay.rs ──

public sealed record RectVm
{
    public int X { get; init; }
    public int Y { get; init; }
    public int W { get; init; }
    public int H { get; init; }
}

public sealed record OverlayZoneVm
{
    public int Id { get; init; }
    public string Layer { get; init; } = "";
    public RectVm Trigger { get; init; } = new();
    public RectVm Preview { get; init; } = new();
    public int DwellMs { get; init; }
    public bool Outline { get; init; }
    public string Label { get; init; } = "";
    public string Command { get; init; } = "";
}

public sealed record ZoneTableVm
{
    public ulong Generation { get; init; }
    public OverlayZoneVm[] Zones { get; init; } = [];
    public string[] Modifiers { get; init; } = [];
    public string Motion { get; init; } = "";
}

public sealed record DragSessionVm
{
    public ulong Generation { get; init; }
    public string Phase { get; init; } = "";
    public string Command { get; init; } = "";
}

public sealed record RadialItemVm
{
    public string Title { get; init; } = "";
    public string Icon { get; init; } = "";
    public RectVm? Preview { get; init; }
    public bool Enabled { get; init; }
}

public sealed record RadialVm
{
    public bool Visible { get; init; }
    public ulong Generation { get; init; }
    public RadialItemVm[] Items { get; init; } = [];
    public int DeadZone { get; init; }
    public bool Hold { get; init; }
    public bool Commit { get; init; }
    public string Motion { get; init; } = "";
    public string CancelLabel { get; init; } = "";
    public string ChooseCommand { get; init; } = "";
    public string SizeCommand { get; init; } = "";
}

public sealed record GridEditorVm
{
    public bool Visible { get; init; }
    public string Name { get; init; } = "";
    public string Display { get; init; } = "";
    public RectVm Area { get; init; } = new();
    public int Columns { get; init; }
    public int Rows { get; init; }
    public int MaxColumns { get; init; }
    public int MaxRows { get; init; }
    public int Gap { get; init; }
    public int GapOuter { get; init; }
    public int MaxGap { get; init; }
    public int[][] Zones { get; init; } = [];
    public GridLabelsVm Labels { get; init; } = new();
    public string SaveCommand { get; init; } = "";
}

public sealed record GridLabelsVm
{
    public string Title { get; init; } = "";
    public string Hint { get; init; } = "";
    public string Name { get; init; } = "";
    public string Columns { get; init; } = "";
    public string Rows { get; init; } = "";
    public string Gap { get; init; } = "";
    public string GapOuter { get; init; } = "";
    public string Delete { get; init; } = "";
    public string Save { get; init; } = "";
    public string Cancel { get; init; } = "";
}

public sealed record PromptChoiceVm
{
    public string Label { get; init; } = "";
    public string Detail { get; init; } = "";
    public string Command { get; init; } = "";
    public string ArgsJson { get; init; } = "";
}

public sealed record PromptVm
{
    public bool Visible { get; init; }
    public string Title { get; init; } = "";
    public string Body { get; init; } = "";
    public PromptChoiceVm[] Choices { get; init; } = [];
}

// ── sheet.rs ──

public sealed record SheetVm
{
    public string Id { get; init; } = "";
    public bool Visible { get; init; }
    public string Anchor { get; init; } = "";
    public string Icon { get; init; } = "";
    public string Title { get; init; } = "";
    public string Value { get; init; } = "";
    public string Subtitle { get; init; } = "";
    public string Level { get; init; } = "";
    public string Command { get; init; } = "";
    public SheetTabVm[] Tabs { get; init; } = [];
    public ChartVm? Chart { get; init; }
    public SheetSearchVm? Search { get; init; }
    public SheetSectionVm[] Sections { get; init; } = [];
    public SheetButtonVm[] Buttons { get; init; } = [];
    public string Note { get; init; } = "";
    public bool Wide { get; init; }
}

public sealed record SheetTabVm
{
    public string Id { get; init; } = "";
    public string Group { get; init; } = "";
    public string Label { get; init; } = "";
    public bool Selected { get; init; }
    public bool Locked { get; init; }
}

public sealed record SheetSearchVm
{
    public string Id { get; init; } = "";
    public string Value { get; init; } = "";
    public string Placeholder { get; init; } = "";
}

public sealed record SheetSectionVm
{
    public string Title { get; init; } = "";
    public SheetRowVm[] Rows { get; init; } = [];
}

public sealed record SheetRowVm
{
    public string Id { get; init; } = "";
    public bool? Check { get; init; }
    public string Title { get; init; } = "";
    public string Subtitle { get; init; } = "";
    public string Value { get; init; } = "";
    public string Level { get; init; } = "";
    public float? Fraction { get; init; }
    public ControlVm? Control { get; init; }
    public SheetButtonVm[] Actions { get; init; } = [];
}

public sealed record SheetButtonVm
{
    public string Id { get; init; } = "";
    public string Label { get; init; } = "";
    public bool Destructive { get; init; }
    public string? SaveAs { get; init; }
}

public sealed record ChartVm
{
    public ChartSeriesVm[] Series { get; init; } = [];
    public string Top { get; init; } = "";
    public string Bottom { get; init; } = "";
    public string Start { get; init; } = "";
    public string End { get; init; } = "";
    public string Summary { get; init; } = "";
}

public sealed record ChartSeriesVm
{
    public string Label { get; init; } = "";
    public int Color { get; init; }
    public bool Faint { get; init; }
    public float[][][] Segments { get; init; } = [];
}

public sealed record RunnerVm
{
    public bool Active { get; init; }
    public string Character { get; init; } = "";
    public float Fps { get; init; }
    public bool Still { get; init; }
    public float Load { get; init; }
}

public sealed record ActionsVm
{
    public string Target { get; init; } = "";
    public bool OnTile { get; init; }
    public MenuItemVm[] Items { get; init; } = [];
}

public sealed record MenuItemVm
{
    public string Label { get; init; } = "";
    public string Command { get; init; } = "";
    public string ArgsJson { get; init; } = "";
    public bool Selected { get; init; }
}

// ── menubar.rs ──

public sealed record FrameVm
{
    public int X { get; init; }
    public int Y { get; init; }
    public int W { get; init; }
    public int H { get; init; }
}

public sealed record SecondaryBarVm
{
    public bool Visible { get; init; }
    public FrameVm Anchor { get; init; } = new();
    public BarItemVm[] Items { get; init; } = [];
    public string Empty { get; init; } = "";
}

public sealed record BarItemVm
{
    public string Id { get; init; } = "";
    public string Title { get; init; } = "";
    public string AppName { get; init; } = "";
    public string AppId { get; init; } = "";
    public byte[]? ImagePng { get; init; }
}

public sealed record ItemSearchVm
{
    public bool Visible { get; init; }
    public string Query { get; init; } = "";
    public string Placeholder { get; init; } = "";
    public RowVm[] Rows { get; init; } = [];
    public int Selected { get; init; }
    public string Message { get; init; } = "";
    public string Hint { get; init; } = "";
}

public sealed record EditorVm
{
    public bool Visible { get; init; }
    public string Title { get; init; } = "";
    public string State { get; init; } = "";
    public string Detail { get; init; } = "";
    public string[]? Action { get; init; }
    public EditorZoneVm[] Zones { get; init; } = [];
    public bool Editable { get; init; }
    public string Note { get; init; } = "";
    public string ShortcutLabel { get; init; } = "";
}

public sealed record EditorZoneVm
{
    public string Id { get; init; } = "";
    public string Title { get; init; } = "";
    public string Empty { get; init; } = "";
    public EditorItemVm[] Items { get; init; } = [];
}

public sealed record EditorItemVm
{
    public string Id { get; init; } = "";
    public string Title { get; init; } = "";
    public string AppName { get; init; } = "";
    public string AppId { get; init; } = "";
    public byte[]? ImagePng { get; init; }
    public bool Locked { get; init; }
    public string Note { get; init; } = "";
}

public sealed record ConsentVm
{
    public bool Visible { get; init; }
    public string Kind { get; init; } = "";
    public string Title { get; init; } = "";
    public string[] Body { get; init; } = [];
    public string Accept { get; init; } = "";
    public string Decline { get; init; } = "";
    public string OsSettings { get; init; } = "";
}

public sealed record AppearanceVm
{
    public BarLayerVm[] Layers { get; init; } = [];
}

public sealed record BarLayerVm
{
    public string Display { get; init; } = "";
    public FrameVm Frame { get; init; } = new();
    public FrameVm[] Segments { get; init; } = [];
    public float Radius { get; init; }
    public string[] Tint { get; init; } = [];
    public float Opacity { get; init; }
    public string BorderColor { get; init; } = "";
    public float BorderWidth { get; init; }
    public bool Shadow { get; init; }
}

// ── 태그가 붙은 열거형 (한 레코드에 모든 변형의 칸을 둔다) ──

public sealed record PaletteMode
{
    public string Mode { get; init; } = "root";
    public string Chip { get; init; } = "";
    public string ArgLabel { get; init; } = "";
    public string Title { get; init; } = "";
}

public sealed record ControlVm
{
    public string Kind { get; init; } = "";
    public bool On { get; init; }
    /// 숫자이거나 문자열이다.
    public JsonElement Value { get; init; }
    public double Min { get; init; }
    public double Max { get; init; }
    public double Step { get; init; }
    public string Unit { get; init; } = "";
    public string[][] Options { get; init; } = [];
    public string[] Values { get; init; } = [];
    public string? Conflict { get; init; }
    /// 버튼 행: `Command`가 없으면 값 `true`를 보낸다.
    public string Label { get; init; } = "";
    public string? Command { get; init; }
    public string ArgsJson { get; init; } = "";
    public bool Destructive { get; init; }

    [JsonIgnore] public double Number => Value.ValueKind == JsonValueKind.Number ? Value.GetDouble() : 0;
    [JsonIgnore] public string Text => Value.ValueKind == JsonValueKind.String ? Value.GetString() ?? "" : Value.ToString();
}

public sealed record ShellRequest
{
    public string Request { get; init; } = "";
    public string? Url { get; init; }
    public string? Path { get; init; }
    public string? Permission { get; init; }
    public string? Theme { get; init; }
    /// `edit_file`의 줄 번호.
    public int? Line { get; init; }
}

// ── core_views.rs ──

public sealed record DialogButtonVm
{
    public string Id { get; init; } = "";
    public string Label { get; init; } = "";
    /// normal | primary | destructive | cancel
    public string Style { get; init; } = "normal";
    public bool Enabled { get; init; } = true;
}

public sealed record DialogVm
{
    public string Id { get; init; } = "";
    public bool Visible { get; init; }
    public string Title { get; init; } = "";
    public string Text { get; init; } = "";
    /// 지금 단계와 전체.
    public int[]? Step { get; init; }
    public string? Code { get; init; }
    public bool Prose { get; init; }
    public SettingSectionVm[] Sections { get; init; } = [];
    public DialogButtonVm[] Buttons { get; init; } = [];
    public string? Error { get; init; }
    public bool AcceptsDrop { get; init; }
}

public sealed record CheatRowVm
{
    public string Keys { get; init; } = "";
    public string Title { get; init; } = "";
    public string Command { get; init; } = "";
}

public sealed record CheatGroupVm
{
    public string Title { get; init; } = "";
    public CheatRowVm[] Rows { get; init; } = [];
}

public sealed record CheatSheetVm
{
    public bool Visible { get; init; }
    public string Title { get; init; } = "";
    public string Query { get; init; } = "";
    public string Placeholder { get; init; } = "";
    public CheatGroupVm[] Groups { get; init; } = [];
    public string? Empty { get; init; }
}
