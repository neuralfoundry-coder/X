// 압축 화면의 뷰 모델 (x-viewmodel/src/archive.rs). 다른 화면의 같은 이름과 겹치지 않게 앞에 Archive를 붙인다.
namespace XShell;

public sealed record ArchiveOptionVm
{
    public string Value { get; init; } = "";
    public string Label { get; init; } = "";
    public string[] Detail { get; init; } = [];
}

public sealed record ArchiveFieldVm
{
    public string Id { get; init; } = "";
    public string Kind { get; init; } = "";
    public string Label { get; init; } = "";
    public string Value { get; init; } = "";
    public ArchiveOptionVm[] Options { get; init; } = [];
    public bool Live { get; init; }
}

public sealed record ArchiveButtonVm
{
    public string Id { get; init; } = "";
    public string Label { get; init; } = "";
    public bool Default { get; init; }
    public bool Cancel { get; init; }
}

public sealed record ArchiveDialogVm
{
    public ulong Id { get; init; }
    public bool Visible { get; init; }
    public string Title { get; init; } = "";
    public string Message { get; init; } = "";
    public string Error { get; init; } = "";
    public ArchiveFieldVm[] Fields { get; init; } = [];
    public ArchiveButtonVm[] Buttons { get; init; } = [];
}

public sealed record ArchivePickVm
{
    public ulong Id { get; init; }
    public bool Folder { get; init; }
    public string Title { get; init; } = "";
    public string Button { get; init; } = "";
    public string Start { get; init; } = "";
    public string[] Recent { get; init; } = [];
    public string RecentLabel { get; init; } = "";
}

public sealed record ArchiveJobVm
{
    public string Id { get; init; } = "";
    public string Icon { get; init; } = "";
    public string Title { get; init; } = "";
    public string Detail { get; init; } = "";
    public float? Fraction { get; init; }
    public bool Running { get; init; }
    public ActionVm[] Buttons { get; init; } = [];
    public string[] Notes { get; init; } = [];
}

public sealed record ArchiveJobsVm
{
    public bool Show { get; init; }
    public string Title { get; init; } = "";
    public string Empty { get; init; } = "";
    public ArchiveJobVm[] Jobs { get; init; } = [];
}

public sealed record ArchiveColumnVm
{
    public string Id { get; init; } = "";
    public string Label { get; init; } = "";
}

public sealed record ArchiveEntryVm
{
    public string Path { get; init; } = "";
    public string Name { get; init; } = "";
    public string Icon { get; init; } = "";
    public int Depth { get; init; }
    public bool Dir { get; init; }
    public bool Expanded { get; init; }
    public string Size { get; init; } = "";
    public string Packed { get; init; } = "";
    public string Modified { get; init; } = "";
    public bool Encrypted { get; init; }
    public string Warning { get; init; } = "";
}

public sealed record ArchivePreviewVm
{
    public string Path { get; init; } = "";
    public string Title { get; init; } = "";
    public string Text { get; init; } = "";
    public string Rgba { get; init; } = "";
    public int Width { get; init; }
    public int Height { get; init; }
    public string Note { get; init; } = "";
}

public sealed record ArchiveBrowserVm
{
    public ulong Id { get; init; }
    public bool Visible { get; init; }
    public string Title { get; init; } = "";
    public string Notice { get; init; } = "";
    public string Search { get; init; } = "";
    public string SearchLabel { get; init; } = "";
    public ArchiveColumnVm[] Columns { get; init; } = [];
    public string Sort { get; init; } = "";
    public bool Descending { get; init; }
    public int Total { get; init; }
    public int Offset { get; init; }
    public ArchiveEntryVm[] Rows { get; init; } = [];
    public string Status { get; init; } = "";
    public ArchiveOptionVm[] Encodings { get; init; } = [];
    public string Encoding { get; init; } = "";
    public string EncodingLabel { get; init; } = "";
    public ArchivePreviewVm? Preview { get; init; }
    public string ExtractSelected { get; init; } = "";
    public string ExtractAll { get; init; } = "";
}

public sealed record ArchivePromiseVm
{
    public ulong Token { get; init; }
    public bool Ok { get; init; }
}
