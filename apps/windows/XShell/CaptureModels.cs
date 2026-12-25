// 캡처 화면의 뷰 모델 (x-viewmodel capture.rs, capture_select.rs). 좌표는 전역 논리 픽셀이고 소수일 수 있다.
using System.Text.Json;

namespace XShell;

/// 코어가 가진 이미지. 내용은 `Frames`로 빌려 읽는다.
public sealed record FrameRef
{
    public ulong Id { get; init; }
    public int W { get; init; }
    public int H { get; init; }
}

public readonly record struct AreaVm(double X, double Y, double W, double H)
{
    public double Right => X + W;
    public double Bottom => Y + H;
    public bool Contains(double x, double y) => x >= X && x < Right && y >= Y && y < Bottom;
}

public sealed record ButtonVm
{
    public string Id { get; init; } = "";
    public string Icon { get; init; } = "";
    public string Label { get; init; } = "";
    public bool On { get; init; }
    /// 쓸 수 없는 이유. 없으면 쓸 수 있다.
    public string? Disabled { get; init; }
}

// ── 선택 오버레이 ──

public sealed record CaptureOverlayVm
{
    public bool Visible { get; init; }
    public ulong Session { get; init; }
    public string Init { get; init; } = "";
    public OverlayDisplayVm[] Displays { get; init; } = [];
    public bool Freeze { get; init; }
    public string? Hint { get; init; }
    public ButtonVm[] Toolbar { get; init; } = [];
    public string[] Ratios { get; init; } = [];
}

public sealed record OverlayDisplayVm
{
    public string Id { get; init; } = "";
    public AreaVm Frame { get; init; }
    public FrameRef? Image { get; init; }
}

public sealed record SelectState
{
    /// area | window | color | ruler
    public string Mode { get; init; } = "";
    public AreaVm? Rect { get; init; }
    public AreaVm? Highlight { get; init; }
    public string Size { get; init; } = "";
    public double[] SizeAt { get; init; } = [];
    public double[][] Handles { get; init; } = [];
    public bool Toolbar { get; init; }
    public double[] ToolbarAt { get; init; } = [];
    public double[] Crosshair { get; init; } = [];
    public LoupeVm? Loupe { get; init; }
    public RulerVm? Ruler { get; init; }
    public int Ratio { get; init; }
    public string? CopyColor { get; init; }
    /// 뜯어보지 않고 그대로 코어에 돌려준다.
    public JsonElement? Outcome { get; init; }
}

public sealed record LoupeVm
{
    public double X { get; init; }
    public double Y { get; init; }
    public int Side { get; init; }
    public int Zoom { get; init; }
    public byte[] Pixels { get; init; } = [];
    public string Position { get; init; } = "";
    public string Color { get; init; } = "";
    public byte[] Swatch { get; init; } = [];
}

public sealed record RulerVm
{
    public double[] From { get; init; } = [];
    public double[] To { get; init; } = [];
    public string Label { get; init; } = "";
    public double[][][] Guides { get; init; } = [];
}

public sealed record CountdownVm
{
    public bool Visible { get; init; }
    public int Seconds { get; init; }
    public AreaVm Area { get; init; }
}

// ── 썸네일, 고정 창 ──

public sealed record ThumbsVm
{
    public string Corner { get; init; } = "";
    public ThumbVm[] Items { get; init; } = [];
}

public sealed record ThumbVm
{
    public long Id { get; init; }
    public FrameRef Image { get; init; } = new();
    public string Label { get; init; } = "";
    public ButtonVm[] Buttons { get; init; } = [];
    public string? File { get; init; }
}

public sealed record PinsVm
{
    public PinVm[] Items { get; init; } = [];
}

public sealed record PinVm
{
    public long Id { get; init; }
    public FrameRef Image { get; init; } = new();
    public AreaVm Frame { get; init; }
    public double Opacity { get; init; }
    public bool ClickThrough { get; init; }
    public string Label { get; init; } = "";
    public ButtonVm[] Menu { get; init; } = [];
}

// ── 편집기 ──

public sealed record MarkupVm
{
    public bool Visible { get; init; }
    public string Title { get; init; } = "";
    public FrameRef Image { get; init; } = new();
    public AreaVm Crop { get; init; }
    /// 그리기 명령. 원문을 열쇠로 써서 바뀌지 않은 도형을 다시 만들지 않는다.
    public JsonElement[] Prims { get; init; } = [];
    public AreaVm? Selection { get; init; }
    public double[][] Handles { get; init; } = [];
    public AreaVm? CropDraft { get; init; }
    public ButtonVm[] Tools { get; init; } = [];
    public byte[][] Colors { get; init; } = [];
    public byte[] Color { get; init; } = [];
    public double Width { get; init; }
    public double[] WidthRange { get; init; } = [];
    public string WidthLabel { get; init; } = "";
    public ButtonVm[] Options { get; init; } = [];
    public string[] Fonts { get; init; } = [];
    public string Font { get; init; } = "";
    public ButtonVm[] Actions { get; init; } = [];
    public string Status { get; init; } = "";
    public SuggestionVm[] Suggestions { get; init; } = [];
    public string? SuggestionLabel { get; init; }
    public string AcceptAll { get; init; } = "";
    public TextInputVm? TextInput { get; init; }
}

/// path | text | patch
public sealed record PrimVm
{
    public string Op { get; init; } = "";
    /// `{"M":[x,y]}`, `{"L":[x,y]}`, `{"C":[6개]}`, `"Z"`
    public JsonElement[] Cmds { get; init; } = [];
    public byte[]? Fill { get; init; }
    public byte[]? Stroke { get; init; }
    public double Width { get; init; }
    public bool Multiply { get; init; }
    public double X { get; init; }
    public double Y { get; init; }
    public string Text { get; init; } = "";
    public string Font { get; init; } = "";
    public double Size { get; init; }
    public bool Bold { get; init; }
    public byte[] Color { get; init; } = [];
    public AreaVm Rect { get; init; }
    public FrameRef? Image { get; init; }
}

public sealed record SuggestionVm
{
    public uint Id { get; init; }
    public AreaVm Rect { get; init; }
    public string Label { get; init; } = "";
}

public sealed record TextInputVm
{
    public ulong Token { get; init; }
    public double X { get; init; }
    public double Y { get; init; }
    public string Text { get; init; } = "";
    public string Font { get; init; } = "";
    public double Size { get; init; }
    public bool Bold { get; init; }
    public byte[] Color { get; init; } = [];
}

// ── 녹화, 스크롤, 보통 창 ──

public sealed record RecordVm
{
    /// off | setup | recording | trim
    public string Phase { get; init; } = "";
    public AreaVm Area { get; init; }
    public bool ShowBorder { get; init; }
    public ButtonVm[] Toggles { get; init; } = [];
    public string Start { get; init; } = "";
    public string Cancel { get; init; } = "";
    public bool Paused { get; init; }
    public string Path { get; init; } = "";
    public ulong DurationMs { get; init; }
    public ulong StartMs { get; init; }
    public ulong EndMs { get; init; }
    public string Save { get; init; } = "";
    public string Discard { get; init; } = "";
    public string RangeLabel { get; init; } = "";
}

public sealed record ScrollVm
{
    public bool Visible { get; init; }
    public AreaVm Area { get; init; }
    public string Text { get; init; } = "";
    public string Stop { get; init; } = "";
}

public sealed record PermissionVm
{
    public bool Visible { get; init; }
    public string Title { get; init; } = "";
    public string Body { get; init; } = "";
    public ButtonVm[] Buttons { get; init; } = [];
}

public sealed record HistoryVm
{
    public bool Visible { get; init; }
    public string Title { get; init; } = "";
    public string Query { get; init; } = "";
    public string Placeholder { get; init; } = "";
    public HistoryItemVm[] Items { get; init; } = [];
    public string[][] Apps { get; init; } = [];
    public string[][] Modes { get; init; } = [];
    public string[][] Dates { get; init; } = [];
    public string App { get; init; } = "";
    public string Mode { get; init; } = "";
    public string Date { get; init; } = "";
    public string? Message { get; init; }
    public bool More { get; init; }
}

public sealed record HistoryItemVm
{
    public long Id { get; init; }
    public FrameRef? Image { get; init; }
    public string Title { get; init; } = "";
    public string Subtitle { get; init; } = "";
    public bool Kept { get; init; }
    public ButtonVm[] Menu { get; init; } = [];
}

public sealed record CodeVm
{
    public bool Visible { get; init; }
    public string Text { get; init; } = "";
    public ButtonVm[] Buttons { get; init; } = [];
}
