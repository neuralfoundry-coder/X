//! 직접 선언한 C API (CoreGraphics, ApplicationServices, IOKit, mach).
//! 공개 헤더의 시그니처를 그대로 옮겼다. `Boolean`(unsigned char)은 `u8`, C99 `bool`은 `bool`.
#![allow(non_upper_case_globals, non_snake_case, dead_code)]

use std::ffi::{c_char, c_void};

pub use core_foundation_sys::array::CFArrayRef;
pub use core_foundation_sys::base::{CFAllocatorRef, CFTypeRef};
pub use core_foundation_sys::dictionary::{CFDictionaryRef, CFMutableDictionaryRef};
pub use core_foundation_sys::mach_port::CFMachPortRef;
pub use core_foundation_sys::runloop::{CFRunLoopRef, CFRunLoopSourceRef};
pub use core_foundation_sys::set::CFSetRef;
pub use core_foundation_sys::string::CFStringRef;

// ───────────────────────────── CoreGraphics ─────────────────────────────

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct CGPoint {
    pub x: f64,
    pub y: f64,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct CGSize {
    pub width: f64,
    pub height: f64,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct CGRect {
    pub origin: CGPoint,
    pub size: CGSize,
}

pub type CGEventRef = *mut c_void;
pub type CGEventSourceRef = *mut c_void;
pub type CGEventTapProxy = *mut c_void;
pub type CGDirectDisplayID = u32;
pub type CGDisplayModeRef = *mut c_void;

pub type CGEventTapCallBack =
    unsafe extern "C" fn(proxy: CGEventTapProxy, ty: u32, event: CGEventRef, user_info: *mut c_void) -> CGEventRef;
pub type CGDisplayReconfigurationCallBack =
    unsafe extern "C" fn(display: CGDirectDisplayID, flags: u32, user_info: *mut c_void);

// CGEventTapLocation
pub const kCGHIDEventTap: u32 = 0;
pub const kCGSessionEventTap: u32 = 1;
// CGEventTapPlacement / Options
pub const kCGHeadInsertEventTap: u32 = 0;
pub const kCGEventTapOptionDefault: u32 = 0;
pub const kCGEventTapOptionListenOnly: u32 = 1;

// CGEventType
pub const kCGEventLeftMouseDown: u32 = 1;
pub const kCGEventLeftMouseUp: u32 = 2;
pub const kCGEventRightMouseDown: u32 = 3;
pub const kCGEventRightMouseUp: u32 = 4;
pub const kCGEventMouseMoved: u32 = 5;
pub const kCGEventLeftMouseDragged: u32 = 6;
pub const kCGEventRightMouseDragged: u32 = 7;
pub const kCGEventKeyDown: u32 = 10;
pub const kCGEventKeyUp: u32 = 11;
pub const kCGEventFlagsChanged: u32 = 12;
pub const kCGEventScrollWheel: u32 = 22;
pub const kCGEventOtherMouseDown: u32 = 25;
pub const kCGEventOtherMouseUp: u32 = 26;
pub const kCGEventOtherMouseDragged: u32 = 27;
pub const kCGEventTapDisabledByTimeout: u32 = 0xFFFF_FFFE;
pub const kCGEventTapDisabledByUserInput: u32 = 0xFFFF_FFFF;
pub const kCGAnyInputEventType: u32 = !0;

// CGEventField
pub const kCGMouseEventButtonNumber: u32 = 3;
pub const kCGKeyboardEventAutorepeat: u32 = 8;
pub const kCGKeyboardEventKeycode: u32 = 9;
pub const kCGScrollWheelEventDeltaAxis1: u32 = 11;
pub const kCGScrollWheelEventDeltaAxis2: u32 = 12;
pub const kCGEventSourceUnixProcessID: u32 = 41;
pub const kCGEventSourceUserData: u32 = 42;
pub const kCGScrollWheelEventIsContinuous: u32 = 88;
pub const kCGScrollWheelEventFixedPtDeltaAxis1: u32 = 93;
pub const kCGScrollWheelEventFixedPtDeltaAxis2: u32 = 94;
pub const kCGScrollWheelEventPointDeltaAxis1: u32 = 96;
pub const kCGScrollWheelEventPointDeltaAxis2: u32 = 97;

// CGEventFlags
pub const kCGEventFlagMaskAlphaShift: u64 = 0x0001_0000;
pub const kCGEventFlagMaskShift: u64 = 0x0002_0000;
pub const kCGEventFlagMaskControl: u64 = 0x0004_0000;
pub const kCGEventFlagMaskAlternate: u64 = 0x0008_0000;
pub const kCGEventFlagMaskCommand: u64 = 0x0010_0000;
pub const kCGEventFlagMaskSecondaryFn: u64 = 0x0080_0000;
// IOLLEvent.h 장치별 수식키 비트 (NX_DEVICE*KEYMASK)
pub const NX_DEVICELCTLKEYMASK: u64 = 0x0000_0001;
pub const NX_DEVICELSHIFTKEYMASK: u64 = 0x0000_0002;
pub const NX_DEVICERSHIFTKEYMASK: u64 = 0x0000_0004;
pub const NX_DEVICELCMDKEYMASK: u64 = 0x0000_0008;
pub const NX_DEVICERCMDKEYMASK: u64 = 0x0000_0010;
pub const NX_DEVICELALTKEYMASK: u64 = 0x0000_0020;
pub const NX_DEVICERALTKEYMASK: u64 = 0x0000_0040;
pub const NX_DEVICERCTLKEYMASK: u64 = 0x0000_2000;

// CGScrollEventUnit
pub const kCGScrollEventUnitPixel: u32 = 0;
pub const kCGScrollEventUnitLine: u32 = 1;

// CGEventSourceStateID
pub const kCGEventSourceStateCombinedSessionState: i32 = 0;
pub const kCGEventSourceStateHIDSystemState: i32 = 1;

// CGWindowListOption
pub const kCGWindowListOptionOnScreenOnly: u32 = 1;
pub const kCGWindowListExcludeDesktopElements: u32 = 1 << 4;

pub const kCGDisplayBeginConfigurationFlag: u32 = 1;

// CGWindowListOption
pub const kCGWindowListOptionAll: u32 = 0;

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    pub fn CGEventTapCreate(
        tap: u32,
        place: u32,
        options: u32,
        events_of_interest: u64,
        callback: CGEventTapCallBack,
        user_info: *mut c_void,
    ) -> CFMachPortRef;
    pub fn CGEventTapEnable(tap: CFMachPortRef, enable: bool);
    pub fn CGEventTapIsEnabled(tap: CFMachPortRef) -> bool;
    pub fn CGEventCreate(source: CGEventSourceRef) -> CGEventRef;
    pub fn CGEventCreateMouseEvent(source: CGEventSourceRef, ty: u32, at: CGPoint, button: u32) -> CGEventRef;
    pub fn CGEventSetType(event: CGEventRef, ty: u32);
    pub fn CGEventGetLocation(event: CGEventRef) -> CGPoint;
    pub fn CGGetDisplaysWithPoint(point: CGPoint, max: u32, displays: *mut CGDirectDisplayID, count: *mut u32) -> i32;
    pub fn CGDisplayModeGetRefreshRate(mode: CGDisplayModeRef) -> f64;
    pub fn CGWindowListCopyWindowInfo(option: u32, relative_to: u32) -> CFArrayRef;
    pub fn CGRectMakeWithDictionaryRepresentation(dict: CFDictionaryRef, rect: *mut CGRect) -> bool;
    pub fn CGEventGetType(event: CGEventRef) -> u32;
    pub fn CGEventGetIntegerValueField(event: CGEventRef, field: u32) -> i64;
    pub fn CGEventSetIntegerValueField(event: CGEventRef, field: u32, value: i64);
    pub fn CGEventGetDoubleValueField(event: CGEventRef, field: u32) -> f64;
    pub fn CGEventSetDoubleValueField(event: CGEventRef, field: u32, value: f64);
    pub fn CGEventGetFlags(event: CGEventRef) -> u64;
    pub fn CGEventSetFlags(event: CGEventRef, flags: u64);
    pub fn CGEventCreateKeyboardEvent(source: CGEventSourceRef, keycode: u16, key_down: bool) -> CGEventRef;
    pub fn CGEventCreateScrollWheelEvent2(
        source: CGEventSourceRef,
        units: u32,
        wheel_count: u32,
        wheel1: i32,
        wheel2: i32,
        wheel3: i32,
    ) -> CGEventRef;
    pub fn CGEventPost(tap: u32, event: CGEventRef);
    pub fn CGEventSourceSecondsSinceLastEventType(state: i32, event_type: u32) -> f64;

    pub fn CGPreflightListenEventAccess() -> bool;
    pub fn CGRequestListenEventAccess() -> bool;
    pub fn CGPreflightScreenCaptureAccess() -> bool;
    pub fn CGRequestScreenCaptureAccess() -> bool;

    pub fn CGGetActiveDisplayList(max: u32, displays: *mut CGDirectDisplayID, count: *mut u32) -> i32;
    pub fn CGDisplayBounds(display: CGDirectDisplayID) -> CGRect;
    pub fn CGMainDisplayID() -> CGDirectDisplayID;
    pub fn CGDisplayIsBuiltin(display: CGDirectDisplayID) -> i32;
    pub fn CGDisplayMirrorsDisplay(display: CGDirectDisplayID) -> CGDirectDisplayID;
    pub fn CGDisplayCopyDisplayMode(display: CGDirectDisplayID) -> CGDisplayModeRef;
    pub fn CGDisplayModeGetPixelWidth(mode: CGDisplayModeRef) -> usize;
    pub fn CGDisplayModeGetWidth(mode: CGDisplayModeRef) -> usize;
    pub fn CGDisplayModeRelease(mode: CGDisplayModeRef);
    pub fn CGDisplayRegisterReconfigurationCallback(
        callback: CGDisplayReconfigurationCallBack,
        user_info: *mut c_void,
    ) -> i32;
}

// ───────────────────────────── 접근성 (HIServices) ─────────────────────────────

pub type AXUIElementRef = *const c_void;
pub type AXValueRef = *const c_void;
pub type AXObserverRef = *mut c_void;
pub type AXObserverCallback =
    unsafe extern "C" fn(observer: AXObserverRef, element: AXUIElementRef, name: CFStringRef, refcon: *mut c_void);
pub const kAXErrorSuccess: i32 = 0;
pub const kAXValueCGPointType: u32 = 1;
pub const kAXValueCGSizeType: u32 = 2;

#[link(name = "ApplicationServices", kind = "framework")]
unsafe extern "C" {
    pub static kAXTrustedCheckOptionPrompt: CFStringRef;
    pub fn AXIsProcessTrusted() -> u8;
    pub fn AXIsProcessTrustedWithOptions(options: CFDictionaryRef) -> u8;
    pub fn AXUIElementGetTypeID() -> usize;
    pub fn AXUIElementCreateApplication(pid: i32) -> AXUIElementRef;
    pub fn AXUIElementCopyAttributeValue(el: AXUIElementRef, attr: CFStringRef, value: *mut CFTypeRef) -> i32;
    pub fn AXUIElementSetAttributeValue(el: AXUIElementRef, attr: CFStringRef, value: CFTypeRef) -> i32;
    pub fn AXUIElementIsAttributeSettable(el: AXUIElementRef, attr: CFStringRef, settable: *mut u8) -> i32;
    pub fn AXUIElementPerformAction(el: AXUIElementRef, action: CFStringRef) -> i32;
    pub fn AXUIElementGetPid(el: AXUIElementRef, pid: *mut i32) -> i32;
    pub fn AXUIElementSetMessagingTimeout(el: AXUIElementRef, seconds: f32) -> i32;
    pub fn AXObserverCreate(pid: i32, callback: AXObserverCallback, out: *mut AXObserverRef) -> i32;
    pub fn AXObserverAddNotification(
        observer: AXObserverRef,
        element: AXUIElementRef,
        name: CFStringRef,
        refcon: *mut c_void,
    ) -> i32;
    pub fn AXObserverGetRunLoopSource(observer: AXObserverRef) -> CFRunLoopSourceRef;
    /// ColorSync. ApplicationServices가 다시 내보낸다. Create 규칙.
    pub fn CGDisplayCreateUUIDFromDisplayID(display: CGDirectDisplayID) -> *const c_void;
    pub fn AXValueCreate(ty: u32, value: *const c_void) -> AXValueRef;
    pub fn AXValueGetValue(value: AXValueRef, ty: u32, out: *mut c_void) -> u8;
}

// ───────────────────────────── IOKit ─────────────────────────────

pub type IoObject = u32;
pub type IOHIDManagerRef = *mut c_void;
pub type IOHIDDeviceRef = *mut c_void;
pub type IOHIDDeviceCallback =
    unsafe extern "C" fn(context: *mut c_void, result: i32, sender: *mut c_void, device: IOHIDDeviceRef);
pub type IOHIDValueRef = *mut c_void;
pub type IOHIDElementRef = *mut c_void;
pub type IOHIDValueCallback =
    unsafe extern "C" fn(context: *mut c_void, result: i32, sender: *mut c_void, value: IOHIDValueRef);
pub type IOPowerSourceCallbackType = unsafe extern "C" fn(context: *mut c_void);

pub type IOServiceInterestCallback =
    unsafe extern "C" fn(context: *mut c_void, service: IoObject, message: u32, argument: *mut c_void);

pub const kIOMainPortDefault: u32 = 0;
pub const kIOPMAssertionLevelOn: u32 = 255;

#[link(name = "IOKit", kind = "framework")]
unsafe extern "C" {
    pub fn IOServiceMatching(name: *const c_char) -> CFMutableDictionaryRef;
    pub fn IOServiceGetMatchingService(main_port: u32, matching: CFDictionaryRef) -> IoObject;
    pub fn IOServiceGetMatchingServices(main_port: u32, matching: CFDictionaryRef, iter: *mut IoObject) -> i32;
    pub fn IOIteratorNext(iter: IoObject) -> IoObject;
    pub fn IOObjectRelease(obj: IoObject) -> i32;
    pub fn IORegistryEntryCreateCFProperty(
        entry: IoObject,
        key: CFStringRef,
        allocator: CFAllocatorRef,
        options: u32,
    ) -> CFTypeRef;

    pub fn IOPMAssertionCreateWithName(assertion_type: CFStringRef, level: u32, name: CFStringRef, id: *mut u32)
    -> i32;
    pub fn IOPMAssertionRelease(id: u32) -> i32;

    pub fn IOPSCopyPowerSourcesInfo() -> CFTypeRef;
    pub fn IOPSCopyPowerSourcesList(blob: CFTypeRef) -> CFArrayRef;
    pub fn IOPSGetPowerSourceDescription(blob: CFTypeRef, ps: CFTypeRef) -> CFDictionaryRef;
    pub fn IOPSGetProvidingPowerSourceType(snapshot: CFTypeRef) -> CFStringRef;
    pub fn IOPSCopyExternalPowerAdapterDetails() -> CFDictionaryRef;
    pub fn IONotificationPortCreate(main_port: u32) -> *mut c_void;
    pub fn IONotificationPortGetRunLoopSource(port: *mut c_void) -> CFRunLoopSourceRef;
    pub fn IOServiceAddInterestNotification(
        port: *mut c_void,
        service: IoObject,
        interest: *const c_char,
        callback: IOServiceInterestCallback,
        context: *mut c_void,
        notification: *mut IoObject,
    ) -> i32;
    pub fn IOPSNotificationCreateRunLoopSource(
        callback: IOPowerSourceCallbackType,
        context: *mut c_void,
    ) -> CFRunLoopSourceRef;

    pub fn IOHIDManagerCreate(allocator: CFAllocatorRef, options: u32) -> IOHIDManagerRef;
    pub fn IOHIDManagerSetDeviceMatchingMultiple(manager: IOHIDManagerRef, multiple: CFArrayRef);
    pub fn IOHIDManagerCopyDevices(manager: IOHIDManagerRef) -> CFSetRef;
    pub fn IOHIDManagerRegisterDeviceMatchingCallback(
        manager: IOHIDManagerRef,
        callback: IOHIDDeviceCallback,
        context: *mut c_void,
    );
    pub fn IOHIDManagerRegisterDeviceRemovalCallback(
        manager: IOHIDManagerRef,
        callback: IOHIDDeviceCallback,
        context: *mut c_void,
    );
    pub fn IOHIDManagerScheduleWithRunLoop(manager: IOHIDManagerRef, runloop: CFRunLoopRef, mode: CFStringRef);
    pub fn IOHIDManagerUnscheduleFromRunLoop(manager: IOHIDManagerRef, runloop: CFRunLoopRef, mode: CFStringRef);
    pub fn IOHIDManagerOpen(manager: IOHIDManagerRef, options: u32) -> i32;
    pub fn IOHIDManagerClose(manager: IOHIDManagerRef, options: u32) -> i32;
    pub fn IOHIDManagerSetInputValueMatchingMultiple(manager: IOHIDManagerRef, multiple: CFArrayRef);
    pub fn IOHIDManagerRegisterInputValueCallback(
        manager: IOHIDManagerRef,
        callback: IOHIDValueCallback,
        context: *mut c_void,
    );
    pub fn IOHIDValueGetElement(value: IOHIDValueRef) -> IOHIDElementRef;
    pub fn IOHIDElementGetDevice(element: IOHIDElementRef) -> IOHIDDeviceRef;
    pub fn IOHIDDeviceGetProperty(device: IOHIDDeviceRef, key: CFStringRef) -> CFTypeRef;

    pub fn IOHIDEventSystemClientCreateSimpleClient(allocator: CFAllocatorRef) -> *mut c_void;
    pub fn IOHIDEventSystemClientSetProperty(client: *mut c_void, key: CFStringRef, value: CFTypeRef) -> u8;
    pub fn IOHIDEventSystemClientCopyServices(client: *mut c_void) -> CFArrayRef;
    pub fn IOHIDServiceClientSetProperty(service: *mut c_void, key: CFStringRef, value: CFTypeRef) -> u8;
    pub fn IOHIDServiceClientCopyProperty(service: *mut c_void, key: CFStringRef) -> CFTypeRef;
    pub fn IOHIDEventSystemClientCopyProperty(client: *mut c_void, key: CFStringRef) -> CFTypeRef;
}

// ───────────────────────────── mach ─────────────────────────────

pub const PROCESSOR_CPU_LOAD_INFO: i32 = 2;
pub const HOST_VM_INFO64: i32 = 4;

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct VmStatistics64 {
    pub free_count: u32,
    pub active_count: u32,
    pub inactive_count: u32,
    pub wire_count: u32,
    pub zero_fill_count: u64,
    pub reactivations: u64,
    pub pageins: u64,
    pub pageouts: u64,
    pub faults: u64,
    pub cow_faults: u64,
    pub lookups: u64,
    pub hits: u64,
    pub purges: u64,
    pub purgeable_count: u32,
    pub speculative_count: u32,
    pub decompressions: u64,
    pub compressions: u64,
    pub swapins: u64,
    pub swapouts: u64,
    pub compressor_page_count: u32,
    pub throttled_count: u32,
    pub external_page_count: u32,
    pub internal_page_count: u32,
    pub total_uncompressed_pages_in_compressor: u64,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct MachTimebaseInfo {
    pub numer: u32,
    pub denom: u32,
}

unsafe extern "C" {
    pub static mach_task_self_: u32;
    pub fn mach_host_self() -> u32;
    pub fn host_processor_info(
        host: u32,
        flavor: i32,
        out_processor_count: *mut u32,
        out_processor_info: *mut *mut i32,
        out_processor_info_count: *mut u32,
    ) -> i32;
    pub fn host_statistics64(host: u32, flavor: i32, info: *mut i32, count: *mut u32) -> i32;
    pub fn vm_deallocate(task: u32, address: usize, size: usize) -> i32;
    pub fn mach_port_deallocate(task: u32, name: u32) -> i32;
    pub fn mach_timebase_info(info: *mut MachTimebaseInfo) -> i32;
}
