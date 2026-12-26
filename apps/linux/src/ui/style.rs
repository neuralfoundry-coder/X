//! 모양: 디자인 토큰과 GTK CSS. 색은 토큰이나 테마의 이름 있는 색만 쓴다.

use std::cell::Cell;

use gtk::{gdk, gio, glib, prelude::*};

#[allow(dead_code)]
pub mod token {
    include!(concat!(env!("OUT_DIR"), "/tokens.rs"));
}

const RULES: &str = "
.x-floating { background: transparent; }
.x-surface { background: var(--x-surface); color: var(--x-ink); }
.x-palette { border-radius: var(--x-palette-radius); border: 1px solid alpha(currentColor, 0.15); }
.x-popup { border-radius: var(--x-radius-large); border: 1px solid alpha(currentColor, 0.15); }
.x-hud { border-radius: var(--x-hud-radius); border: 1px solid alpha(currentColor, 0.15);
  padding: var(--x-space-2) var(--x-space-4); min-height: calc(var(--x-hud-height) - 2 * var(--x-space-2)); }
.x-square, .x-square .x-surface { border-radius: 0; }
.x-input { font-size: var(--x-type-input-size); min-height: var(--x-palette-input-height); padding: 0 var(--x-space-4); }
.x-row { min-height: var(--x-palette-row-height); padding: 0 var(--x-space-4); margin: 1px 6px;
  border-radius: var(--x-radius-small); font-size: var(--x-type-body-size); }
.x-row.x-selected { background: var(--x-color-brand); color: white; }
.x-dim { opacity: 0.6; }
.x-caption { font-size: var(--x-type-caption-size); }
.x-title { font-size: var(--x-type-title-size); font-weight: 600; }
.x-mono { font-family: monospace; font-size: var(--x-type-mono-size); }
.x-number { font-feature-settings: \"tnum\"; }
.x-chip { background: alpha(currentColor, 0.1); border-radius: var(--x-radius-small);
  padding: var(--x-space-1) var(--x-space-2); font-size: var(--x-type-caption-size); }
.x-tile { min-width: var(--x-panel-tile-size); min-height: var(--x-panel-tile-size);
  background: alpha(currentColor, 0.06); border-radius: var(--x-radius-medium); padding: var(--x-space-1);
  border: none; box-shadow: none; }
.x-tile.x-on { background: alpha(var(--x-color-brand), 0.25); }
.x-tile.x-attention { background: alpha(var(--x-color-status-warning), 0.25); }
.x-tile.x-focus { box-shadow: inset 0 0 0 2px var(--x-color-brand); }
.x-tab { padding: 2px var(--x-space-2); min-height: 0; font-size: var(--x-type-caption-size); }
.x-tab.x-on { background: alpha(var(--x-color-brand), 0.3); }
.x-ok { color: var(--x-color-status-ok); }
.x-warning { color: var(--x-color-status-warning); }
.x-critical, .x-error { color: var(--x-color-status-critical); }
.x-value { font-size: var(--x-type-title-size); font-weight: 600; }
.x-arrow { min-width: 16px; min-height: 16px; padding: 0; }
.x-highlight { background: alpha(var(--x-color-brand), 0.15); border-radius: var(--x-radius-small); }
.x-bar { border-radius: var(--x-radius-medium); border: 1px solid alpha(currentColor, 0.15);
  padding: var(--x-space-1) var(--x-space-2); }
.x-tool { min-width: 24px; min-height: 24px; padding: 2px 4px; font-size: var(--x-type-caption-size); }
.x-tool.x-on { background: alpha(var(--x-color-brand), 0.35); }
.x-card { background: rgba(0,0,0,0.6); border-radius: var(--x-radius-medium); border: 1px solid rgba(255,255,255,0.4); }
.x-pin { border: 1px solid alpha(currentColor, 0.3); }
.x-countdown { background: rgba(0,0,0,0.75); color: white; border-radius: 9999px; font-weight: 600;
  font-size: calc(var(--x-capture-countdown-size) / 2); }
.x-group { padding: var(--x-space-3); border-radius: var(--x-radius-medium);
  border: 1px solid alpha(currentColor, 0.15); }
.x-modified { color: var(--x-color-brand); }
";

thread_local! {
    static DARK: Cell<bool> = const { Cell::new(false) };
    /// `light`, `dark`, `system`
    static FORCED: Cell<Option<bool>> = const { Cell::new(None) };
    static SYSTEM: Cell<bool> = const { Cell::new(false) };
    static CSS: gtk::CssProvider = gtk::CssProvider::new();
}

pub fn dark() -> bool {
    DARK.get()
}

pub fn color(c: token::Color) -> [f64; 4] {
    c[usize::from(dark())]
}

pub fn set_source(cr: &gtk::cairo::Context, c: [f64; 4], alpha: f64) {
    cr.set_source_rgba(c[0], c[1], c[2], c[3] * alpha);
}

fn reload() {
    let on = FORCED.get().unwrap_or_else(|| SYSTEM.get());
    DARK.set(on);
    if let Some(s) = gtk::Settings::default() {
        s.set_gtk_application_prefer_dark_theme(on);
    }
    // 테마의 창 색을 그대로 쓴다. 이름 있는 색이라 고대비 테마도 따른다.
    let base = "  --x-surface: @theme_bg_color;\n  --x-ink: @theme_fg_color;\n";
    CSS.with(|c| c.load_from_string(&format!(":root {{\n{}{base}}}\n{RULES}", token::CSS[usize::from(on)])));
}

/// 데스크톱의 밝기 선택을 포털에서 읽고 지켜본다. 밝기가 바뀌면 `changed`를 부른다.
pub fn init(changed: impl Fn() + 'static) {
    if let Some(d) = gdk::Display::default() {
        CSS.with(|c| gtk::style_context_add_provider_for_display(&d, c, gtk::STYLE_PROVIDER_PRIORITY_APPLICATION));
    }
    reload();
    glib::spawn_future_local(async move {
        let p = gio::DBusProxy::for_bus_future(
            gio::BusType::Session,
            gio::DBusProxyFlags::NONE,
            None,
            "org.freedesktop.portal.Desktop",
            "/org/freedesktop/portal/desktop",
            "org.freedesktop.portal.Settings",
        )
        .await;
        let Ok(p) = p else { return };
        let (ns, key) = ("org.freedesktop.appearance", "color-scheme");
        let args = (ns, key).to_variant();
        let mut now = 0;
        if let Ok(v) = p.call_future("ReadOne", Some(&args), gio::DBusCallFlags::NONE, 2000).await {
            now = v.child_value(0).as_variant().and_then(|v| v.get::<u32>()).unwrap_or(0);
        }
        let (tx, mut rx) = futures::channel::mpsc::unbounded();
        let _ = tx.unbounded_send(now);
        p.connect_g_signal(move |_, _, signal, args| {
            if signal == "SettingChanged"
                && let Some((n, k, v)) = args.get::<(String, String, glib::Variant)>()
                && (n.as_str(), k.as_str()) == (ns, key)
            {
                let _ = tx.unbounded_send(v.get::<u32>().unwrap_or(0));
            }
        });
        while let Some(v) = futures::StreamExt::next(&mut rx).await {
            if SYSTEM.replace(v == 1) != (v == 1) {
                reload();
                changed();
            }
        }
        drop(p);
    });
}

pub fn force(theme: &str) {
    FORCED.set(match theme {
        "light" => Some(false),
        "dark" => Some(true),
        _ => None,
    });
    reload();
}

/// 모션을 줄일까. `pref`는 뷰 모델의 `system` | `full` | `reduced`.
pub fn reduced(pref: &str) -> bool {
    let on = || gtk::Settings::default().is_none_or(|s| s.is_gtk_enable_animations());
    pref == "reduced" || (pref != "full" && !on())
}

pub fn level_class(l: x_viewmodel::Level) -> Option<&'static str> {
    match l {
        x_viewmodel::Level::Normal => None,
        x_viewmodel::Level::Warning => Some("x-warning"),
        x_viewmodel::Level::Critical => Some("x-critical"),
    }
}
