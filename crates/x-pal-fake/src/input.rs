//! 입력 허브·포인터·장치의 가짜 상태와 시험용 조작.

use std::collections::BTreeMap;

use x_pal::input::{Chord, Decision, EventMeta, InputHub, Mods, RawEvent};
use x_pal::{Capability, Devices, InputDevice, Listener, PalError, PalResult, PointerSettings, PointerValues};

use crate::{Call, Fake, Profile};

#[derive(Default)]
pub struct InputWorld {
    /// 지금 눌린 채로 합성한 조합.
    pub pressed: Vec<Chord>,
    /// 합성한 일의 순서.
    pub synth: Vec<Synth>,
    /// `synthesize_scroll_with`가 받은 수식키.
    pub scroll_mods: Vec<Mods>,
    pub releases: usize,
    pub frame_us: Option<u64>,
    pub window_under_pointer: Option<u64>,
    /// OS가 알리지 않고 훅을 끊은 상태.
    pub hook_dead: bool,
    pub device_pointer: BTreeMap<String, PointerValues>,
    pub curve: Option<Vec<(f64, f64)>>,
    pub swipes: Option<std::sync::Arc<x_pal::touch::SwipeSink>>,
    device_listeners: Vec<Listener<()>>,
    natural_listeners: Vec<Listener<()>>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Synth {
    Chord(Chord, bool),
    Click(u8),
}

impl Fake {
    /// 부가 정보와 함께 입력 이벤트를 주입한다. 훅이 없으면 `Pass`.
    pub fn inject_with(&self, ev: RawEvent, meta: EventMeta, now_us: u64) -> Decision {
        self.with(|w| w.hook.as_mut().map_or(Decision::Pass, |core| core.on_event_with(&ev, &meta, now_us)))
    }

    /// 트랙패드를 쓴다. 듣는 곳이 없으면 `false`.
    pub fn swipe(&self, chord: x_pal::touch::SwipeChord) -> bool {
        let sink = self.with(|w| w.input.swipes.clone());
        sink.map(|s| s(chord)).is_some()
    }

    /// 장치를 꽂거나 뺀다.
    pub fn set_devices(&self, devices: Vec<InputDevice>) {
        let ls = self.with(|w| {
            w.devices = devices;
            std::mem::take(&mut w.input.device_listeners)
        });
        ls.iter().for_each(|l| l(()));
        self.with(|w| w.input.device_listeners.extend(ls));
    }

    /// 사용자가 OS 설정에서 스크롤 방향을 바꾼다.
    pub fn set_natural_scroll(&self, natural: bool) {
        let ls = self.with(|w| {
            w.natural_scroll = Some(natural);
            std::mem::take(&mut w.input.natural_listeners)
        });
        ls.iter().for_each(|l| l(()));
        self.with(|w| w.input.natural_listeners.extend(ls));
    }
}

impl InputHub for Fake {
    fn capabilities(&self) -> Capability {
        self.cap("input")
    }
    fn install(&self, core: x_pal::input::HookCore) -> PalResult<()> {
        self.check("input")?;
        self.with(|w| {
            w.hook = Some(core);
            w.input.hook_dead = false;
        });
        Ok(())
    }
    fn uninstall(&self) {
        // 큐의 다른 쪽을 쥔 스레드를 깨울 수 있으므로 잠금 밖에서 버린다.
        drop(self.with(|w| w.hook.take()));
    }
    fn installed(&self) -> bool {
        self.with(|w| w.hook.is_some())
    }
    fn alive(&self) -> bool {
        self.with(|w| w.hook.is_some() && !w.input.hook_dead)
    }
    fn synthesize_scroll(&self, dx_px: f64, dy_px: f64) -> PalResult<()> {
        self.log(Call::SynthScroll(dx_px, dy_px));
        Ok(())
    }
    fn synthesize_scroll_with(&self, dx_px: f64, dy_px: f64, mods: Mods) -> PalResult<()> {
        self.with(|w| w.input.scroll_mods.push(mods));
        self.synthesize_scroll(dx_px, dy_px)
    }
    fn synthesize_chord(&self, chord: Chord, down: bool) -> PalResult<()> {
        self.check("input")?;
        self.with(|w| {
            w.input.synth.push(Synth::Chord(chord, down));
            w.input.pressed.retain(|c| *c != chord);
            if down {
                w.input.pressed.push(chord);
            }
        });
        Ok(())
    }
    fn synthesize_click(&self, button: u8) -> PalResult<()> {
        self.with(|w| w.input.synth.push(Synth::Click(button)));
        Ok(())
    }
    fn release_synthesized(&self) {
        self.with(|w| {
            w.input.releases += 1;
            for c in std::mem::take(&mut w.input.pressed) {
                w.input.synth.push(Synth::Chord(c, false));
            }
        });
    }
    fn watch_swipes(&self, sink: Option<x_pal::touch::SwipeSink>) -> PalResult<()> {
        if sink.is_some() {
            if self.profile != Profile::Macos {
                return Err(x_pal::PalError::unsupported("pal.input.swipe_unsupported"));
            }
            self.check("input")?;
        }
        self.with(|w| w.input.swipes = sink.map(std::sync::Arc::new));
        Ok(())
    }
    fn frame_interval_us(&self) -> Option<u64> {
        self.with(|w| w.input.frame_us)
    }
    fn window_under_pointer(&self) -> Option<u64> {
        self.with(|w| w.input.window_under_pointer)
    }
}

fn merge(to: &mut PointerValues, v: PointerValues) {
    to.speed = v.speed.or(to.speed);
    to.acceleration = v.acceleration.or(to.acceleration);
}

impl PointerSettings for Fake {
    fn capabilities(&self) -> Capability {
        self.cap("pointer")
    }
    fn get(&self) -> PalResult<PointerValues> {
        self.check("pointer")?;
        Ok(self.with(|w| w.pointer))
    }
    fn set(&self, values: PointerValues) -> PalResult<()> {
        self.check("pointer")?;
        self.log(Call::PointerSet(values));
        self.with(|w| merge(&mut w.pointer, values));
        Ok(())
    }
    fn restore(&self, original: PointerValues) -> PalResult<()> {
        self.check("pointer")?;
        self.log(Call::PointerSet(original));
        self.with(|w| w.pointer = original);
        Ok(())
    }
    fn natural_scroll(&self) -> PalResult<Option<bool>> {
        Ok(self.with(|w| w.natural_scroll))
    }
    fn watch_natural_scroll(&self, listener: Listener<()>) {
        self.with(|w| w.input.natural_listeners.push(listener));
    }
    /// Windows에는 장치별 포인터 설정이 없다 (FR-INP-042).
    fn device_capabilities(&self) -> Capability {
        if self.profile == Profile::Windows {
            return Capability::unsupported("pal.pointer.per_device");
        }
        self.cap("pointer.device")
    }
    fn get_device(&self, id: &str) -> PalResult<PointerValues> {
        self.device_capabilities().require()?;
        self.with(|w| {
            if !w.devices.iter().any(|d| d.id == id) {
                return Err(PalError::NotFound);
            }
            Ok(w.input.device_pointer.get(id).copied().unwrap_or(w.pointer))
        })
    }
    fn set_device(&self, id: &str, values: PointerValues) -> PalResult<()> {
        let mut v = self.get_device(id)?;
        merge(&mut v, values);
        self.with(|w| w.input.device_pointer.insert(id.to_string(), v));
        Ok(())
    }
    fn restore_device(&self, id: &str, original: PointerValues) -> PalResult<()> {
        self.get_device(id)?;
        self.with(|w| w.input.device_pointer.insert(id.to_string(), original));
        Ok(())
    }
    fn curve_capabilities(&self) -> Capability {
        self.cap("pointer.curve")
    }
    fn set_curve(&self, points: Option<&[(f64, f64)]>) -> PalResult<()> {
        self.curve_capabilities().require()?;
        self.with(|w| w.input.curve = points.map(<[_]>::to_vec));
        Ok(())
    }
}

impl Devices for Fake {
    fn capabilities(&self) -> Capability {
        self.cap("devices")
    }
    fn list(&self) -> PalResult<Vec<InputDevice>> {
        self.check("devices")?;
        Ok(self.with(|w| w.devices.clone()))
    }
    fn watch(&self, listener: Listener<()>) {
        self.with(|w| w.input.device_listeners.push(listener));
    }
}
