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

    [DllImport(Dll)] public static extern ushort uniffi_x_ffi_checksum_method_xcore_module_intent();
    [DllImport(Dll)] public static extern ushort uniffi_x_ffi_checksum_func_frame_acquire();
    [DllImport(Dll)] public static extern ushort uniffi_x_ffi_checksum_func_frame_release();
    [DllImport(Dll)] public static extern ushort uniffi_x_ffi_checksum_func_capture_selection();
    [DllImport(Dll)] public static extern ushort uniffi_x_ffi_checksum_method_captureselection_state();
    [DllImport(Dll)] public static extern ushort uniffi_x_ffi_checksum_method_captureselection_pointer_move();
    [DllImport(Dll)] public static extern ushort uniffi_x_ffi_checksum_method_captureselection_pointer_down();
    [DllImport(Dll)] public static extern ushort uniffi_x_ffi_checksum_method_captureselection_pointer_up();
    [DllImport(Dll)] public static extern ushort uniffi_x_ffi_checksum_method_captureselection_key();
    [DllImport(Dll)] public static extern ushort uniffi_x_ffi_checksum_method_captureselection_action();
    [DllImport(Dll)] public static extern ushort uniffi_x_ffi_checksum_method_captureselection_set_ratio();
    [DllImport(Dll)] public static extern ushort uniffi_x_ffi_checksum_method_captureselection_set_mode();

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
    [DllImport(Dll)] public static extern void uniffi_x_ffi_fn_method_xcore_module_intent(ulong ptr, RustBuffer module, RustBuffer surface, RustBuffer json, CallStatus* status);
    [DllImport(Dll)] public static extern void uniffi_x_ffi_fn_method_xcore_panel(ulong ptr, sbyte visible, CallStatus* status);
    [DllImport(Dll)] public static extern void uniffi_x_ffi_fn_method_xcore_shutdown(ulong ptr, CallStatus* status);

    // 캡처 (x-ffi capture.rs)
    [DllImport(Dll)] public static extern RustBuffer uniffi_x_ffi_fn_func_frame_acquire(ulong id, CallStatus* status);
    [DllImport(Dll)] public static extern void uniffi_x_ffi_fn_func_frame_release(ulong id, CallStatus* status);
    [DllImport(Dll)] public static extern RustBuffer uniffi_x_ffi_fn_func_capture_selection(RustBuffer init, CallStatus* status);
    [DllImport(Dll)] public static extern ulong uniffi_x_ffi_fn_clone_captureselection(ulong handle, CallStatus* status);
    [DllImport(Dll)] public static extern void uniffi_x_ffi_fn_free_captureselection(ulong handle, CallStatus* status);
    [DllImport(Dll)] public static extern RustBuffer uniffi_x_ffi_fn_method_captureselection_state(ulong ptr, CallStatus* status);
    [DllImport(Dll)] public static extern RustBuffer uniffi_x_ffi_fn_method_captureselection_pointer_move(ulong ptr, double x, double y, sbyte shift, sbyte alt, CallStatus* status);
    [DllImport(Dll)] public static extern RustBuffer uniffi_x_ffi_fn_method_captureselection_pointer_down(ulong ptr, double x, double y, uint button, uint clicks, sbyte shift, sbyte alt, CallStatus* status);
    [DllImport(Dll)] public static extern RustBuffer uniffi_x_ffi_fn_method_captureselection_pointer_up(ulong ptr, double x, double y, sbyte shift, sbyte alt, CallStatus* status);
    [DllImport(Dll)] public static extern RustBuffer uniffi_x_ffi_fn_method_captureselection_key(ulong ptr, RustBuffer name, sbyte shift, sbyte alt, sbyte command, CallStatus* status);
    [DllImport(Dll)] public static extern RustBuffer uniffi_x_ffi_fn_method_captureselection_action(ulong ptr, RustBuffer id, CallStatus* status);
    [DllImport(Dll)] public static extern RustBuffer uniffi_x_ffi_fn_method_captureselection_set_ratio(ulong ptr, uint index, CallStatus* status);
    [DllImport(Dll)] public static extern RustBuffer uniffi_x_ffi_fn_method_captureselection_set_mode(ulong ptr, RustBuffer init, CallStatus* status);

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
        && uniffi_x_ffi_checksum_method_shellcallbacks_on_view() == 17446
        && uniffi_x_ffi_checksum_method_xcore_module_intent() == 19761
        && uniffi_x_ffi_checksum_func_frame_acquire() == 60181
        && uniffi_x_ffi_checksum_func_frame_release() == 15791
        && uniffi_x_ffi_checksum_func_capture_selection() == 53882
        && uniffi_x_ffi_checksum_method_captureselection_state() == 6442
        && uniffi_x_ffi_checksum_method_captureselection_pointer_move() == 23947
        && uniffi_x_ffi_checksum_method_captureselection_pointer_down() == 58303
        && uniffi_x_ffi_checksum_method_captureselection_pointer_up() == 3144
        && uniffi_x_ffi_checksum_method_captureselection_key() == 22451
        && uniffi_x_ffi_checksum_method_captureselection_action() == 30453
        && uniffi_x_ffi_checksum_method_captureselection_set_ratio() == 13074
        && uniffi_x_ffi_checksum_method_captureselection_set_mode() == 18630;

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

    /// `Option`으로 온 것. 비었으면 빈 배열이고, 아니면 표식 뒤의 바이트다 (UniFFI는 큰 끝 먼저).
    public static byte[] LiftOption(RustBuffer b)
    {
        var raw = b.Len > 1 && b.Data[0] == 1 ? new ReadOnlySpan<byte>(b.Data + 1, checked((int)b.Len - 1)).ToArray() : [];
        CallStatus st = default;
        ffi_x_ffi_rustbuffer_free(b, &st);
        return raw;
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
        if (vm.Command.Length > 0) Invoke(vm.Command, new Dictionary<string, object?> { ["sheet"] = vm.Id, ["id"] = id, ["value"] = value }, "panel");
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

    /// 모듈이 띄운 화면의 입력을 그 모듈에 돌려준다.
    public void Module(string module, string surface, object payload)
    {
        if (core == 0) return;
        Ffi.CallStatus st = default;
        Ffi.uniffi_x_ffi_fn_method_xcore_module_intent(Handle(), Ffi.Lower(module), Ffi.Lower(surface), Ffi.Lower(JsonSerializer.Serialize(payload)), &st);
        Ffi.Check(st);
    }

    public void Capture(string surface, Dictionary<string, object?> intent) => Module("capture", surface, intent);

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

/// 선택 오버레이의 상태 기계. 판정은 모두 Rust에 있고 (x-viewmodel), UI 스레드에서 바로 부른다.
public sealed unsafe class CaptureSelection : IDisposable
{
    private ulong handle;

    private CaptureSelection(ulong h) => handle = h;

    /// 읽을 수 없는 값이면 `null`이다.
    public static CaptureSelection? Create(string init)
    {
        Ffi.CallStatus st = default;
        var b = Ffi.uniffi_x_ffi_fn_func_capture_selection(Ffi.Lower(init), &st);
        Ffi.Check(st);
        var raw = Ffi.LiftOption(b);
        return raw.Length == 8 ? new(System.Buffers.Binary.BinaryPrimitives.ReadUInt64BigEndian(raw)) : null;
    }

    private static sbyte B(bool v) => (sbyte)(v ? 1 : 0);

    private ulong Clone()
    {
        Ffi.CallStatus st = default;
        var h = Ffi.uniffi_x_ffi_fn_clone_captureselection(handle, &st);
        Ffi.Check(st);
        return h;
    }

    private static string Done(Ffi.RustBuffer b, Ffi.CallStatus st)
    {
        Ffi.Check(st);
        return Ffi.Lift(b);
    }

    public string State()
    {
        Ffi.CallStatus st = default;
        var r = Ffi.uniffi_x_ffi_fn_method_captureselection_state(Clone(), &st);
        return Done(r, st);
    }

    public string Move(double x, double y, bool shift, bool alt)
    {
        Ffi.CallStatus st = default;
        var r = Ffi.uniffi_x_ffi_fn_method_captureselection_pointer_move(Clone(), x, y, B(shift), B(alt), &st);
        return Done(r, st);
    }

    public string Down(double x, double y, uint button, uint clicks, bool shift, bool alt)
    {
        Ffi.CallStatus st = default;
        var r = Ffi.uniffi_x_ffi_fn_method_captureselection_pointer_down(Clone(), x, y, button, clicks, B(shift), B(alt), &st);
        return Done(r, st);
    }

    public string Up(double x, double y, bool shift, bool alt)
    {
        Ffi.CallStatus st = default;
        var r = Ffi.uniffi_x_ffi_fn_method_captureselection_pointer_up(Clone(), x, y, B(shift), B(alt), &st);
        return Done(r, st);
    }

    public string Key(string name, bool shift, bool alt, bool command)
    {
        Ffi.CallStatus st = default;
        var r = Ffi.uniffi_x_ffi_fn_method_captureselection_key(Clone(), Ffi.Lower(name), B(shift), B(alt), B(command), &st);
        return Done(r, st);
    }

    public string Action(string id)
    {
        Ffi.CallStatus st = default;
        var r = Ffi.uniffi_x_ffi_fn_method_captureselection_action(Clone(), Ffi.Lower(id), &st);
        return Done(r, st);
    }

    public string SetRatio(int index)
    {
        Ffi.CallStatus st = default;
        var r = Ffi.uniffi_x_ffi_fn_method_captureselection_set_ratio(Clone(), (uint)Math.Max(index, 0), &st);
        return Done(r, st);
    }

    public string SetMode(string init)
    {
        Ffi.CallStatus st = default;
        var r = Ffi.uniffi_x_ffi_fn_method_captureselection_set_mode(Clone(), Ffi.Lower(init), &st);
        return Done(r, st);
    }

    public void Dispose()
    {
        if (handle == 0) return;
        Ffi.CallStatus st = default;
        Ffi.uniffi_x_ffi_fn_free_captureselection(handle, &st);
        handle = 0;
    }
}
