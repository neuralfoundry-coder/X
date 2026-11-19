//! 자기 CFRunLoop를 가진 백그라운드 스레드.
//!
//! 멈춤은 version 0 런루프 소스로 한다. `CFRunLoopStop`을 직접 부르면 루프가 아직 돌기 전에
//! 호출됐을 때 무시되는 경쟁이 생기지만, 신호된 소스는 루프가 돌기 시작하면 반드시 처리된다.

use std::ffi::c_void;
use std::ptr;
use std::sync::mpsc;
use std::thread::JoinHandle;

use core_foundation_sys::base::{CFIndex, CFRelease, kCFAllocatorDefault};
use core_foundation_sys::runloop::{
    CFRunLoopAddSource, CFRunLoopGetCurrent, CFRunLoopRef, CFRunLoopRun, CFRunLoopSourceContext,
    CFRunLoopSourceCreate, CFRunLoopSourceRef, CFRunLoopSourceSignal, CFRunLoopStop, CFRunLoopWakeUp,
    kCFRunLoopCommonModes,
};

/// 런루프 스레드 손잡이. drop하면 멈추고 합류한다.
pub struct RunLoopThread {
    runloop: usize,
    stop_source: usize,
    join: Option<JoinHandle<()>>,
}

pub type Teardown = Box<dyn FnOnce()>;

extern "C" fn stop_perform(_info: *const c_void) {
    // SAFETY: 이 콜백은 소스가 등록된 런루프 스레드에서만 불린다.
    unsafe { CFRunLoopStop(CFRunLoopGetCurrent()) };
}

impl RunLoopThread {
    /// 스레드를 띄우고 `setup`으로 소스를 붙인 뒤 런루프를 돌린다.
    /// `setup`이 돌려준 정리 함수는 런루프가 끝난 뒤 같은 스레드에서 돈다.
    pub fn spawn<F>(name: &str, setup: F) -> Result<Self, String>
    where
        F: FnOnce(CFRunLoopRef) -> Result<Teardown, String> + Send + 'static,
    {
        let (tx, rx) = mpsc::channel::<Result<(usize, usize), String>>();
        let join = std::thread::Builder::new()
            .name(name.to_string())
            .spawn(move || {
                // SAFETY: 현재 스레드의 런루프를 얻는다(항상 유효).
                let rl = unsafe { CFRunLoopGetCurrent() };
                let teardown = match setup(rl) {
                    Ok(t) => t,
                    Err(e) => {
                        let _ = tx.send(Err(e));
                        return;
                    }
                };
                let mut ctx = CFRunLoopSourceContext {
                    version: 0,
                    info: ptr::null_mut(),
                    retain: None,
                    release: None,
                    copyDescription: None,
                    equal: None,
                    hash: None,
                    schedule: None,
                    cancel: None,
                    perform: stop_perform,
                };
                // SAFETY: ctx는 호출 동안 유효하고 CF가 내용을 복사한다.
                let src = unsafe { CFRunLoopSourceCreate(kCFAllocatorDefault, 0 as CFIndex, &mut ctx) };
                if src.is_null() {
                    teardown();
                    let _ = tx.send(Err("CFRunLoopSourceCreate".into()));
                    return;
                }
                // SAFETY: rl은 현재 스레드의 런루프, src는 방금 만든 소스.
                unsafe { CFRunLoopAddSource(rl, src, kCFRunLoopCommonModes) };
                let _ = tx.send(Ok((rl as usize, src as usize)));
                // SAFETY: 현재 스레드의 런루프를 돌린다. stop 소스가 신호되면 돌아온다.
                unsafe { CFRunLoopRun() };
                teardown();
            })
            .map_err(|e| e.to_string())?;
        match rx.recv() {
            Ok(Ok((runloop, stop_source))) => Ok(Self { runloop, stop_source, join: Some(join) }),
            Ok(Err(e)) => {
                let _ = join.join();
                Err(e)
            }
            Err(_) => {
                let _ = join.join();
                Err("runloop thread died".into())
            }
        }
    }

    pub fn stop(&mut self) {
        let Some(join) = self.join.take() else { return };
        // SAFETY: 스레드가 아직 합류되지 않았으므로 런루프와 소스는 살아 있다.
        // CFRunLoopSourceSignal·CFRunLoopWakeUp은 다른 스레드에서 불러도 된다.
        unsafe {
            CFRunLoopSourceSignal(self.stop_source as CFRunLoopSourceRef);
            CFRunLoopWakeUp(self.runloop as CFRunLoopRef);
        }
        let _ = join.join();
        // SAFETY: 우리가 Create로 만든 소스를 한 번 해제한다.
        unsafe { CFRelease(self.stop_source as *const c_void) };
    }
}

impl Drop for RunLoopThread {
    fn drop(&mut self) {
        self.stop();
    }
}

/// 멈추지 않는 런루프 스레드를 띄운다(프로세스 수명 감시용).
pub fn spawn_forever<F>(name: &str, setup: F)
where
    F: FnOnce(CFRunLoopRef) -> Result<Teardown, String> + Send + 'static,
{
    match RunLoopThread::spawn(name, setup) {
        Ok(t) => {
            // 프로세스 수명 동안 돈다.
            std::mem::forget(t);
        }
        Err(e) => tracing::warn!(error = %e, "런루프 스레드를 띄우지 못함"),
    }
}
