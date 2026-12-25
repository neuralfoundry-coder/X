// 코어 연결: UniFFI가 내보내는 C ABI를 손으로 선언한다 (ADR-004 대체 계획: 경계가 작아 생성기 없이 맞춘다).
// 시그니처는 uniffi-bindgen이 만든 x_ffiFFI.h와 같아야 한다. 시작할 때 계약 버전과 체크섬을 확인한다.
using System.Runtime.CompilerServices;
using System.Runtime.InteropServices;
using System.Text;
using System.Text.Json;

namespace XShell;

internal static unsafe partial class Ffi
{
    private const string Dll = "x_ffi";
    public const uint Contract = 30;

    [StructLayout(LayoutKind.Sequential)]
    public struct RustBuffer { public ulong Capacity; public ulong Len; public byte* Data; }

    [StructLayout(LayoutKind.Sequential)]
    public struct ForeignBytes { public int Len; public byte* Data; }

    [StructLayout(LayoutKind.Sequential)]
    public struct CallStatus { public sbyte Code; public RustBuffer Error; }

    [StructLayout(LayoutKind.Sequential)]
    public struct CallbackTable
    {
        public delegate* unmanaged[Cdecl]<ulong, void> Free;
        public delegate* unmanaged[Cdecl]<ulong, ulong> Clone;
        public delegate* unmanaged[Cdecl]<ulong, RustBuffer, RustBuffer, void*, CallStatus*, void> OnView;
    }

    [DllImport(Dll)] public static extern uint ffi_x_ffi_uniffi_contract_version();
    [DllImport(Dll)] public static extern ushort uniffi_x_ffi_checksum_method_xcore_invoke();
    [DllImport(Dll)] public static extern ushort uniffi_x_ffi_checksum_method_xcore_palette_intent();
    [DllImport(Dll)] public static extern ushort uniffi_x_ffi_checksum_method_xcore_settings_intent();
    [DllImport(Dll)] public static extern ushort uniffi_x_ffi_checksum_method_xcore_panel();
    [DllImport(Dll)] public static extern ushort uniffi_x_ffi_checksum_method_xcore_shutdown();
    [DllImport(Dll)] public static extern ushort uniffi_x_ffi_checksum_constructor_xcore_new();
    [DllImport(Dll)] public static extern ushort uniffi_x_ffi_checksum_method_shellcallbacks_on_view();

    [DllImport(Dll)] public static extern RustBuffer ffi_x_ffi_rustbuffer_from_bytes(ForeignBytes bytes, CallStatus* status);
    [DllImport(Dll)] public static extern void ffi_x_ffi_rustbuffer_free(RustBuffer buf, CallStatus* status);
    [DllImport(Dll)] public static extern void uniffi_x_ffi_fn_init_callback_vtable_shellcallbacks(CallbackTable* table);

    [DllImport(Dll)] public static extern ulong uniffi_x_ffi_fn_constructor_xcore_new(ulong callbacks, RustBuffer lang, CallStatus* status);
    /// 메서드는 핸들을 하나 소비한다. 부르기 전에 복제한다.
    [DllImport(Dll)] public static extern ulong uniffi_x_ffi_fn_clone_xcore(ulong handle, CallStatus* status);
    [DllImport(Dll)] public static extern void uniffi_x_ffi_fn_free_xcore(ulong handle, CallStatus* status);
    [DllImport(Dll)] public static extern void uniffi_x_ffi_fn_method_xcore_invoke(ulong ptr, RustBuffer command, RustBuffer args, RustBuffer origin, sbyte confirmed, CallStatus* status);
    [DllImport(Dll)] public static extern void uniffi_x_ffi_fn_method_xcore_palette_intent(ulong ptr, RustBuffer json, CallStatus* status);
    [DllImport(Dll)] public static extern void uniffi_x_ffi_fn_method_xcore_settings_intent(ulong ptr, RustBuffer json, CallStatus* status);
    [DllImport(Dll)] public static extern void uniffi_x_ffi_fn_method_xcore_panel(ulong ptr, sbyte visible, CallStatus* status);
    [DllImport(Dll)] public static extern void uniffi_x_ffi_fn_method_xcore_shutdown(ulong ptr, CallStatus* status);

    /// 코어와 같은 배율 표로 바꾸는 좌표 변환 (x-pal-windows).
    [DllImport(Dll)] public static extern void x_win_rect_to_physical(int x, int y, int w, int h, int* rect);
    [DllImport(Dll)] public static extern void x_win_point_to_logical(int x, int y, int* point);

    /// 체크섬이 다르면 DLL과 셸이 다른 판이다.
    public static bool Compatible() =>
        ffi_x_ffi_uniffi_contract_version() == Contract
        && uniffi_x_ffi_checksum_method_xcore_invoke() == 28306
        && uniffi_x_ffi_checksum_method_xcore_palette_intent() == 20480
        && uniffi_x_ffi_checksum_method_xcore_settings_intent() == 62156
        && uniffi_x_ffi_checksum_method_xcore_panel() == 33771
        && uniffi_x_ffi_checksum_method_xcore_shutdown() == 29865
        && uniffi_x_ffi_checksum_constructor_xcore_new() == 55843
        && uniffi_x_ffi_checksum_method_shellcallbacks_on_view() == 17446;

    /// 넘겨준 버퍼는 Rust가 푼다.
    public static RustBuffer Lower(string s)
    {
        var b = Encoding.UTF8.GetBytes(s);
        CallStatus st = default;
        fixed (byte* p = b)
            return ffi_x_ffi_rustbuffer_from_bytes(new ForeignBytes { Len = b.Length, Data = p }, &st);
    }

    /// 받은 버퍼는 우리가 푼다.
    public static string Lift(RustBuffer b)
    {
        var s = b.Len == 0 ? "" : Encoding.UTF8.GetString(b.Data, checked((int)b.Len));
        CallStatus st = default;
        ffi_x_ffi_rustbuffer_free(b, &st);
        return s;
    }

    public static void Check(CallStatus st)
    {
        if (st.Code == 0) return;
        var m = st.Error.Data == null ? "" : Lift(st.Error);
        throw new InvalidOperationException($"core call failed ({st.Code}) {m}");
    }
}

public sealed unsafe class CoreBridge
{
    private static Action<string, string>? sink;
    private static Ffi.CallbackTable* table;
    private ulong core;

    /// 콜백 객체는 하나뿐이라 핸들 값에 뜻이 없다. 0은 UniFFI가 쓰지 않는다.
    private const ulong Callbacks = 1;

    [UnmanagedCallersOnly(CallConvs = [typeof(CallConvCdecl)])]
    private static void Free(ulong handle) { }

    [UnmanagedCallersOnly(CallConvs = [typeof(CallConvCdecl)])]
    private static ulong Clone(ulong handle) => handle;

    [UnmanagedCallersOnly(CallConvs = [typeof(CallConvCdecl)])]
    private static void OnView(ulong handle, Ffi.RustBuffer kind, Ffi.RustBuffer json, void* ret, Ffi.CallStatus* status)
    {
        // 예외가 경계를 넘으면 프로세스가 죽는다.
        try
        {
            string k = Ffi.Lift(kind), j = Ffi.Lift(json);
            sink?.Invoke(k, j);
        }
        catch (Exception)
        {
            status->Code = 2;
        }
    }

    public void Start(Action<string, string> onView)
    {
        if (!Ffi.Compatible()) throw new InvalidOperationException("x_ffi.dll version mismatch");
        sink = onView;
        // 코어가 계속 가리키므로 풀지 않는다.
        table = (Ffi.CallbackTable*)NativeMemory.Alloc((nuint)sizeof(Ffi.CallbackTable));
        table->Free = &Free;
        table->Clone = &Clone;
        table->OnView = &OnView;
        Ffi.uniffi_x_ffi_fn_init_callback_vtable_shellcallbacks(table);
        Ffi.CallStatus st = default;
        core = Ffi.uniffi_x_ffi_fn_constructor_xcore_new(Callbacks, Ffi.Lower(Strings.Language), &st);
        Ffi.Check(st);
    }

    private ulong Handle()
    {
        Ffi.CallStatus st = default;
        var h = Ffi.uniffi_x_ffi_fn_clone_xcore(core, &st);
        Ffi.Check(st);
        return h;
    }

    public void Invoke(string id, string argsJson, string origin, bool confirmed = false)
    {
        if (core == 0 || id.Length == 0) return;
        Ffi.CallStatus st = default;
        Ffi.uniffi_x_ffi_fn_method_xcore_invoke(Handle(), Ffi.Lower(id), Ffi.Lower(argsJson.Length == 0 ? "{}" : argsJson),
            Ffi.Lower(origin), (sbyte)(confirmed ? 1 : 0), &st);
        Ffi.Check(st);
    }

    public void Invoke(string id, Dictionary<string, object?>? args = null, string origin = "palette", bool confirmed = false) =>
        Invoke(id, args is null ? "{}" : JsonSerializer.Serialize(args), origin, confirmed);

    /// 시트에서 한 일을 그 시트의 커맨드로 돌려보낸다.
    public void Sheet(SheetVm vm, string id, string value = "")
    {
        if (vm.Command.Length > 0) Invoke(vm.Command, new() { ["sheet"] = vm.Id, ["id"] = id, ["value"] = value }, "panel");
    }

    public void Palette(Dictionary<string, object?> intent)
    {
        if (core == 0) return;
        Ffi.CallStatus st = default;
        Ffi.uniffi_x_ffi_fn_method_xcore_palette_intent(Handle(), Ffi.Lower(JsonSerializer.Serialize(intent)), &st);
        Ffi.Check(st);
    }

    public void Settings(Dictionary<string, object?> intent)
    {
        if (core == 0) return;
        Ffi.CallStatus st = default;
        Ffi.uniffi_x_ffi_fn_method_xcore_settings_intent(Handle(), Ffi.Lower(JsonSerializer.Serialize(intent)), &st);
        Ffi.Check(st);
    }

    public void Panel(bool visible)
    {
        if (core == 0) return;
        Ffi.CallStatus st = default;
        Ffi.uniffi_x_ffi_fn_method_xcore_panel(Handle(), (sbyte)(visible ? 1 : 0), &st);
        Ffi.Check(st);
    }

    public void Shutdown()
    {
        if (core == 0) return;
        Ffi.CallStatus st = default;
        Ffi.uniffi_x_ffi_fn_method_xcore_shutdown(Handle(), &st);
        Ffi.uniffi_x_ffi_fn_free_xcore(core, &st);
        core = 0;
    }
}
