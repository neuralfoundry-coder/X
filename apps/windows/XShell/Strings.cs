// 셸이 스스로 띄우는 몇 안 되는 글. 나머지는 모두 코어가 지역화해서 보낸다.
using System.Globalization;

namespace XShell;

public static class Strings
{
    public static string Language { get; } = CultureInfo.CurrentUICulture.Name is { Length: > 0 } n ? n : "ko";

    private static readonly bool Ko = Language.StartsWith("ko", StringComparison.OrdinalIgnoreCase);

    public static string Palette => Ko ? "팔레트" : "Palette";
    public static string Settings => Ko ? "설정…" : "Settings…";
    public static string SettingsTitle => Ko ? "X 설정" : "X Settings";
    public static string Resume => Ko ? "입력 변환 다시 켜기" : "Resume input transforms";
    public static string Quit => Ko ? "X 종료" : "Quit X";
    public static string Search => Ko ? "검색" : "Search";
    public static string RevealConfig => Ko ? "설정 파일에서 보기" : "Show in config file";
    public static string ResetSection => Ko ? "이 구획 기본값으로 되돌리기" : "Reset this section to defaults";
    public static string ResetKey => Ko ? "기본값으로" : "Reset to default";
    public static string CopyKey => Ko ? "설정 키 복사" : "Copy setting key";
    public static string Diagnostics => Ko ? "진단 파일 만들기" : "Create diagnostics file";
    public static string StartNormally => Ko ? "평소대로 시작" : "Start normally";
    public static string Back => Ko ? "뒤로" : "Back";
}
