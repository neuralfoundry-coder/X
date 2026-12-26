//! CoreFoundation 보조 함수.

use std::ffi::c_void;
use std::path::Path;

use core_foundation::base::{CFType, TCFType};
use core_foundation::boolean::CFBoolean;
use core_foundation::data::CFData;
use core_foundation::number::CFNumber;
use core_foundation::string::CFString;
use core_foundation_sys::dictionary::{CFDictionaryGetValue, CFDictionaryRef};

/// 소유한 CF 객체를 감싼다. `None`이면 NULL.
pub fn owned(ptr: *const c_void) -> Option<CFType> {
    if ptr.is_null() {
        None
    } else {
        // SAFETY: 호출자는 Create/Copy 규칙으로 받은(소유권이 넘어온) 유효한 CF 객체를 넘긴다.
        Some(unsafe { CFType::wrap_under_create_rule(ptr) })
    }
}

/// 빌린 CF 객체를 감싼다(retain 한다).
pub fn borrowed(ptr: *const c_void) -> Option<CFType> {
    if ptr.is_null() {
        None
    } else {
        // SAFETY: 호출자는 Get 규칙으로 받은 유효한 CF 객체를 넘긴다. 여기서 retain한다.
        Some(unsafe { CFType::wrap_under_get_rule(ptr) })
    }
}

/// 사전에서 문자열 키로 값을 꺼낸다.
pub fn dict_get(dict: CFDictionaryRef, key: &str) -> Option<CFType> {
    if dict.is_null() {
        return None;
    }
    let k = CFString::new(key);
    // SAFETY: dict는 유효한 CFDictionary, 키는 살아 있는 CFString이다. 반환값은 Get 규칙이다.
    let v = unsafe { CFDictionaryGetValue(dict, k.as_concrete_TypeRef() as *const c_void) };
    borrowed(v)
}

pub fn as_i64(v: &CFType) -> Option<i64> {
    if let Some(n) = v.downcast::<CFNumber>() {
        return n.to_i64().or_else(|| n.to_f64().map(|f| f as i64));
    }
    v.downcast::<CFBoolean>().map(|b| i64::from(bool::from(b)))
}

pub fn as_f64(v: &CFType) -> Option<f64> {
    v.downcast::<CFNumber>().and_then(|n| n.to_f64())
}

pub fn as_bool(v: &CFType) -> Option<bool> {
    if let Some(b) = v.downcast::<CFBoolean>() {
        return Some(bool::from(b));
    }
    v.downcast::<CFNumber>().and_then(|n| n.to_i64()).map(|n| n != 0)
}

pub fn as_string(v: &CFType) -> Option<String> {
    v.downcast::<CFString>().map(|s| s.to_string())
}

pub fn dict_i64(dict: CFDictionaryRef, key: &str) -> Option<i64> {
    dict_get(dict, key).as_ref().and_then(as_i64)
}

pub fn dict_bool(dict: CFDictionaryRef, key: &str) -> Option<bool> {
    dict_get(dict, key).as_ref().and_then(as_bool)
}

pub fn dict_string(dict: CFDictionaryRef, key: &str) -> Option<String> {
    dict_get(dict, key).as_ref().and_then(as_string)
}

/// plist 파일(XML, 바이너리, 옛 형식 .strings)을 읽는다.
pub fn read_plist(path: &Path) -> Option<CFType> {
    let bytes = std::fs::read(path).ok()?;
    let data = CFData::from_buffer(&bytes);
    let (ptr, _) = core_foundation::propertylist::create_with_data(data, 0).ok()?;
    owned(ptr)
}

/// CFType이 사전이면 그 참조를 돌려준다(수명은 `v`에 묶인다).
pub fn as_dict_ref(v: &CFType) -> Option<CFDictionaryRef> {
    use core_foundation::dictionary::CFDictionary;
    if v.instance_of::<CFDictionary>() { Some(v.as_CFTypeRef() as CFDictionaryRef) } else { None }
}
