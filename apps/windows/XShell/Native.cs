// Win32 창과 그리기. WinUI 창으로는 할 수 없는 것(투명하고 클릭이 통과하는 창, 트레이)만 여기서 한다.
using System.Drawing;
using System.Drawing.Imaging;
using System.Runtime.InteropServices;

namespace XShell;

internal static partial class Native
{
    public delegate nint WndProc(nint hwnd, uint msg, nint w, nint l);

    [StructLayout(LayoutKind.Sequential)] public struct POINT { public int X, Y; }
    [StructLayout(LayoutKind.Sequential)] public struct SIZE { public int W, H; }
    [StructLayout(LayoutKind.Sequential)] public struct RECT { public int Left, Top, Right, Bottom; }
    [StructLayout(LayoutKind.Sequential)] public struct MONITORINFO { public int Size; public RECT Monitor; public RECT Work; public uint Flags; }
    [StructLayout(LayoutKind.Sequential, Pack = 1)] public struct BLENDFUNCTION { public byte Op, Flags, Alpha, Format; }

    [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)]
    public struct WNDCLASS
    {
        public uint Style;
        public nint Proc;
        public int ClsExtra, WndExtra;
        public nint Instance, Icon, Cursor, Background;
        public string? MenuName;
        public string ClassName;
    }

    [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)]
    public struct NOTIFYICONDATA
    {
        public int Size;
        public nint Hwnd;
        public uint Id, Flags, CallbackMessage;
        public nint Icon;
        [MarshalAs(UnmanagedType.ByValTStr, SizeConst = 128)] public string Tip;
        public uint State, StateMask;
        [MarshalAs(UnmanagedType.ByValTStr, SizeConst = 256)] public string Info;
        public uint Version;
        [MarshalAs(UnmanagedType.ByValTStr, SizeConst = 64)] public string InfoTitle;
        public uint InfoFlags;
        public Guid Guid;
        public nint BalloonIcon;
    }

    public const int GWL_STYLE = -16, GWL_EXSTYLE = -20;
    public const long WS_CAPTION = 0x00C00000, WS_THICKFRAME = 0x00040000;
    public const int WS_POPUP = unchecked((int)0x80000000);
    public const int WS_EX_TOPMOST = 0x8, WS_EX_TRANSPARENT = 0x20, WS_EX_TOOLWINDOW = 0x80, WS_EX_LAYERED = 0x80000, WS_EX_NOACTIVATE = 0x08000000;
    public const uint SWP_NOSIZE = 0x1, SWP_NOMOVE = 0x2, SWP_NOACTIVATE = 0x10, SWP_FRAMECHANGED = 0x20, SWP_SHOWWINDOW = 0x40;
    public const int SW_HIDE = 0, SW_SHOWNOACTIVATE = 4, SW_SHOW = 5;
    public const uint WM_CONTEXTMENU = 0x7B, WM_KEYDOWN = 0x100, WM_LBUTTONDOWN = 0x201, WM_MOUSEWHEEL = 0x20A, WM_SETTINGCHANGE = 0x1A, WM_APP = 0x8000;
    public static readonly nint HWND_TOPMOST = -1;

    [DllImport("user32", CharSet = CharSet.Unicode)] public static extern ushort RegisterClassW(ref WNDCLASS c);
    [DllImport("user32", CharSet = CharSet.Unicode)] public static extern nint CreateWindowExW(int ex, string cls, string? name, int style, int x, int y, int w, int h, nint parent, nint menu, nint inst, nint param);
    [DllImport("user32")] public static extern nint DefWindowProcW(nint hwnd, uint msg, nint w, nint l);
    [DllImport("user32")] public static extern bool DestroyWindow(nint hwnd);
    [DllImport("user32")] public static extern bool ShowWindow(nint hwnd, int cmd);
    [DllImport("user32")] public static extern bool SetWindowPos(nint hwnd, nint after, int x, int y, int w, int h, uint flags);
    [DllImport("user32")] public static extern nint GetWindowLongPtrW(nint hwnd, int index);
    [DllImport("user32")] public static extern nint SetWindowLongPtrW(nint hwnd, int index, nint value);
    [DllImport("user32")] public static extern nint GetForegroundWindow();
    [DllImport("user32")] public static extern bool SetForegroundWindow(nint hwnd);
    [DllImport("user32")] public static extern bool IsWindow(nint hwnd);
    [DllImport("user32")] public static extern bool GetCursorPos(out POINT p);
    [DllImport("user32")] public static extern short GetAsyncKeyState(int vk);
    [DllImport("user32")] public static extern nint MonitorFromPoint(POINT p, uint flags);
    [DllImport("user32")] public static extern nint MonitorFromWindow(nint hwnd, uint flags);
    [DllImport("user32")] public static extern bool GetMonitorInfoW(nint mon, ref MONITORINFO info);
    [DllImport("shcore")] public static extern int GetDpiForMonitor(nint mon, int type, out uint x, out uint y);
    [DllImport("user32")] public static extern nint GetDC(nint hwnd);
    [DllImport("user32")] public static extern int ReleaseDC(nint hwnd, nint dc);
    [DllImport("gdi32")] public static extern nint CreateCompatibleDC(nint dc);
    [DllImport("gdi32")] public static extern bool DeleteDC(nint dc);
    [DllImport("gdi32")] public static extern nint SelectObject(nint dc, nint obj);
    [DllImport("gdi32")] public static extern bool DeleteObject(nint obj);
    [DllImport("user32")] public static extern bool UpdateLayeredWindow(nint hwnd, nint dst, ref POINT pos, ref SIZE size, nint src, ref POINT srcPos, int key, ref BLENDFUNCTION blend, int flags);
    [DllImport("user32", EntryPoint = "UpdateLayeredWindow")] public static extern bool FadeLayeredWindow(nint hwnd, nint dst, nint pos, nint size, nint src, nint srcPos, int key, ref BLENDFUNCTION blend, int flags);
    [DllImport("user32")] public static extern nint LoadCursorW(nint inst, nint name);
    [DllImport("user32")] public static extern int GetSystemMetricsForDpi(int index, uint dpi);
    [DllImport("user32")] public static extern bool DestroyIcon(nint icon);
    [DllImport("shell32", CharSet = CharSet.Unicode)] public static extern bool Shell_NotifyIconW(uint msg, ref NOTIFYICONDATA data);
    [DllImport("user32", CharSet = CharSet.Unicode)] public static extern uint RegisterWindowMessageW(string name);
    [DllImport("user32")] public static extern nint CreatePopupMenu();
    [DllImport("user32", CharSet = CharSet.Unicode)] public static extern bool AppendMenuW(nint menu, uint flags, nint id, string? text);
    [DllImport("user32")] public static extern bool DestroyMenu(nint menu);
    [DllImport("user32")] public static extern int TrackPopupMenuEx(nint menu, uint flags, int x, int y, nint hwnd, nint param);
    [DllImport("dwmapi")] public static extern int DwmSetWindowAttribute(nint hwnd, int attr, ref int value, int size);
    [DllImport("kernel32", CharSet = CharSet.Unicode)] public static extern nint GetModuleHandleW(string? name);

    public static bool KeyDown(int vk) => GetAsyncKeyState(vk) < 0;

    /// 지금 눌린 수식키 이름 (코어가 쓰는 이름과 같다).
    public static HashSet<string> Modifiers()
    {
        var s = new HashSet<string>();
        if (KeyDown(0x10)) s.Add("shift");
        if (KeyDown(0x11)) s.Add("ctrl");
        if (KeyDown(0x12)) s.Add("alt");
        if (KeyDown(0x5B) || KeyDown(0x5C)) s.Add("cmd");
        return s;
    }

    public static (Rectangle Work, Rectangle Full, double Scale) Monitor(nint mon)
    {
        var i = new MONITORINFO { Size = Marshal.SizeOf<MONITORINFO>() };
        GetMonitorInfoW(mon, ref i);
        var scale = GetDpiForMonitor(mon, 0, out var dpi, out _) == 0 ? dpi / 96.0 : 1;
        static Rectangle R(RECT r) => Rectangle.FromLTRB(r.Left, r.Top, r.Right, r.Bottom);
        return (R(i.Work), R(i.Monitor), scale);
    }

    public static nint PointerMonitor()
    {
        GetCursorPos(out var p);
        return MonitorFromPoint(p, 2);
    }

    /// 포인터의 논리 좌표.
    public static unsafe (int X, int Y) LogicalPointer()
    {
        GetCursorPos(out var p);
        var o = stackalloc int[2];
        (o[0], o[1]) = (p.X, p.Y);
        Ffi.x_win_point_to_logical(p.X, p.Y, o);
        return (o[0], o[1]);
    }

    public static unsafe Rectangle ToPhysical(int x, int y, int w, int h)
    {
        var o = stackalloc int[4];
        (o[0], o[1], o[2], o[3]) = (x, y, w, h);
        Ffi.x_win_rect_to_physical(x, y, w, h, o);
        return new Rectangle(o[0], o[1], o[2], o[3]);
    }

    public static Rectangle ToPhysical(RectVm r) => ToPhysical(r.X, r.Y, r.W, r.H);
}

/// 메시지를 직접 받는 창.
internal class NativeWindow : IDisposable
{
    private const string Class = "XShellNative";
    private static readonly Dictionary<nint, NativeWindow> All = [];
    // 창 클래스가 가리키는 동안 수거되면 안 된다.
    private static readonly Native.WndProc Proc = Dispatch;
    private static bool registered;

    public nint Hwnd { get; }

    public NativeWindow(int exStyle)
    {
        var inst = Native.GetModuleHandleW(null);
        if (!registered)
        {
            var c = new Native.WNDCLASS { Proc = Marshal.GetFunctionPointerForDelegate(Proc), Instance = inst, Cursor = Native.LoadCursorW(0, 32512), ClassName = Class };
            Native.RegisterClassW(ref c);
            registered = true;
        }
        Hwnd = Native.CreateWindowExW(exStyle, Class, null, Native.WS_POPUP, 0, 0, 0, 0, 0, 0, inst, 0);
        All[Hwnd] = this;
    }

    private static nint Dispatch(nint hwnd, uint msg, nint w, nint l)
    {
        if (All.TryGetValue(hwnd, out var win) && win.OnMessage(msg, w, l) is { } r) return r;
        return Native.DefWindowProcW(hwnd, msg, w, l);
    }

    /// `null`이면 기본 처리에 맡긴다.
    protected virtual nint? OnMessage(uint msg, nint w, nint l) => null;

    public virtual void Dispose()
    {
        All.Remove(Hwnd);
        Native.DestroyWindow(Hwnd);
    }
}

/// 픽셀마다 투명도가 있는 창. 화면 내용을 읽지 않는다.
internal class LayeredWindow(bool clickThrough) : NativeWindow(
    Native.WS_EX_LAYERED | Native.WS_EX_TOOLWINDOW | Native.WS_EX_TOPMOST | Native.WS_EX_NOACTIVATE
    | (clickThrough ? Native.WS_EX_TRANSPARENT : 0))
{
    public bool Visible { get; private set; }

    /// 그림을 그 자리에 보인다. 활성화하지 않는다.
    public void Present(Bitmap image, Point at, double opacity = 1)
    {
        var screen = Native.GetDC(0);
        var dc = Native.CreateCompatibleDC(screen);
        var bmp = image.GetHbitmap(Color.FromArgb(0));
        var old = Native.SelectObject(dc, bmp);
        var pos = new Native.POINT { X = at.X, Y = at.Y };
        var size = new Native.SIZE { W = image.Width, H = image.Height };
        var zero = new Native.POINT();
        // AC_SRC_OVER, AC_SRC_ALPHA
        var blend = new Native.BLENDFUNCTION { Alpha = (byte)Math.Round(Math.Clamp(opacity, 0, 1) * 255), Format = 1 };
        Native.UpdateLayeredWindow(Hwnd, screen, ref pos, ref size, dc, ref zero, 0, ref blend, 2);
        Native.SelectObject(dc, old);
        Native.DeleteObject(bmp);
        Native.DeleteDC(dc);
        Native.ReleaseDC(0, screen);
        if (Visible) return;
        Native.ShowWindow(Hwnd, Native.SW_SHOWNOACTIVATE);
        Visible = true;
    }

    /// 그림은 그대로 두고 투명도만 바꾼다.
    public void Fade(double opacity)
    {
        var blend = new Native.BLENDFUNCTION { Alpha = (byte)Math.Round(Math.Clamp(opacity, 0, 1) * 255), Format = 1 };
        Native.FadeLayeredWindow(Hwnd, 0, 0, 0, 0, 0, 0, ref blend, 2);
    }

    public void Hide()
    {
        if (Visible) Native.ShowWindow(Hwnd, Native.SW_HIDE);
        Visible = false;
    }

    /// 미리 곱한 투명도로 그릴 그림.
    public static Bitmap Canvas(int w, int h) => new(Math.Max(w, 1), Math.Max(h, 1), PixelFormat.Format32bppPArgb);
}
