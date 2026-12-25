// 셸이 스스로 띄우는 몇 안 되는 글. 나머지는 모두 코어가 지역화해서 보낸다.
using System.Globalization;

namespace XShell;

public static class Strings
{
    public static string Language { get; } = CultureInfo.CurrentUICulture.Name is { Length: > 0 } n ? n : "ko";

    private static readonly bool Ko = Language.StartsWith("ko", StringComparison.OrdinalIgnoreCase);

    public static string Palette => Ko ? "팔레트" : "Palette";
    public static string Settings => Ko ? "설정…" : "Settings…";
    public static string Resume => Ko ? "입력 변환 다시 켜기" : "Resume input transforms";
    public static string Quit => Ko ? "X 종료" : "Quit X";
    public static string Browse => Ko ? "다른 위치…" : "Other location…";
    public static string Back => Ko ? "뒤로" : "Back";
}
