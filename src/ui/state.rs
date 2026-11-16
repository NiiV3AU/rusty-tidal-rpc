use std::{
    sync::{Arc, RwLock, atomic::AtomicBool, mpsc::Sender},
    time::Instant,
};

use windows::Win32::{
    Foundation::{HWND, LRESULT},
    Graphics::{Direct2D::ID2D1Factory, DirectWrite::IDWriteFactory},
    UI::WindowsAndMessaging::HCURSOR,
};

use crate::{
    config::{self, AppConfig},
    model::{AppEvent, UiStatusSnapshot},
    ui::{
        layout::{ControlId, DropdownKind, PROVIDERS_ROW_STRIDE},
        theme::{CachedGeometries, RenderResources, TextFormats},
    },
};

pub(crate) const MAX_DISCORD_APP_ID_LEN: usize = 20;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct CountryInputStateMachine {
    pub(crate) text: String,
    pub(crate) focused: bool,
}

#[expect(
    clippy::option_option,
    reason = "Outer Option = edit committed; inner Option = cleared vs value"
)]
impl CountryInputStateMachine {
    pub(crate) fn new(initial: Option<&str>) -> Self {
        Self {
            text: initial.unwrap_or_default().to_owned(),
            focused: false,
        }
    }

    pub(crate) fn on_char(&mut self, ch: char) -> Option<Option<String>> {
        if !ch.is_ascii_alphabetic() {
            return None;
        }
        let upper = ch.to_ascii_uppercase();
        if self.text.len() >= 2 {
            self.text.clear();
        }
        self.text.push(upper);
        if self.text.len() == 2 {
            if config::is_valid_country_code(&self.text) {
                return Some(Some(self.text.clone()));
            }
            return None;
        }
        None
    }

    pub(crate) fn on_backspace(&mut self) -> Option<Option<String>> {
        if self.text.pop().is_some() && self.text.is_empty() {
            return Some(None);
        }
        None
    }

    pub(crate) fn on_finalize(&mut self, current_config: Option<&str>) -> Option<Option<String>> {
        self.focused = false;
        if self.text.is_empty() {
            Some(None)
        } else if config::is_valid_country_code(&self.text) {
            Some(Some(self.text.to_ascii_uppercase()))
        } else {
            current_config
                .unwrap_or_default()
                .clone_into(&mut self.text);
            None
        }
    }

    pub(crate) fn on_escape(&mut self, current_config: Option<&str>) {
        self.focused = false;
        current_config
            .unwrap_or_default()
            .clone_into(&mut self.text);
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct DiscordAppIdInputState {
    pub(crate) text: String,
    pub(crate) focused: bool,
}

#[expect(
    clippy::option_option,
    reason = "Outer Option = edit committed; inner Option = reset to default vs custom ID"
)]
impl DiscordAppIdInputState {
    pub(crate) fn new(initial: Option<&str>) -> Self {
        Self {
            text: initial.unwrap_or_default().to_owned(),
            focused: false,
        }
    }

    pub(crate) fn on_char(&mut self, ch: char) -> bool {
        if !ch.is_ascii_digit() || self.text.len() >= MAX_DISCORD_APP_ID_LEN {
            return false;
        }
        self.text.push(ch);
        true
    }

    pub(crate) fn on_backspace(&mut self) -> bool {
        self.text.pop().is_some()
    }

    pub(crate) fn on_delete(&mut self) -> bool {
        if self.text.is_empty() {
            false
        } else {
            self.text.clear();
            true
        }
    }

    pub(crate) fn on_finalize(&mut self, current_config: Option<&str>) -> Option<Option<String>> {
        self.focused = false;
        let trimmed = self.text.trim();
        if trimmed.is_empty() {
            self.text.clear();
            Some(None)
        } else if config::is_valid_discord_app_id(trimmed) {
            let normalized = trimmed.to_owned();
            self.text.clone_from(&normalized);
            Some(Some(normalized))
        } else {
            current_config
                .unwrap_or_default()
                .clone_into(&mut self.text);
            None
        }
    }

    pub(crate) fn on_escape(&mut self, current_config: Option<&str>) {
        self.focused = false;
        current_config
            .unwrap_or_default()
            .clone_into(&mut self.text);
    }
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct FloatAnim {
    pub(crate) current: f32,
    pub(crate) target: f32,
    pub(crate) start_val: f32,
    pub(crate) start_time: Instant,
}

impl FloatAnim {
    pub(crate) fn new(value: f32) -> Self {
        Self {
            current: value,
            target: value,
            start_val: value,
            start_time: Instant::now(),
        }
    }

    pub(crate) fn new_bool(is_on: bool) -> Self {
        Self::new(if is_on { 1.0 } else { 0.0 })
    }

    pub(crate) fn set_immediate(&mut self, value: f32) {
        self.current = value;
        self.target = value;
        self.start_val = value;
        self.start_time = Instant::now();
    }

    pub(crate) fn set_immediate_bool(&mut self, is_on: bool) {
        self.set_immediate(if is_on { 1.0 } else { 0.0 });
    }

    pub(crate) fn toggle(&mut self, next_on: bool) {
        self.animate_to(if next_on { 1.0 } else { 0.0 });
    }

    pub(crate) fn animate_to(&mut self, next_target: f32) {
        if (self.target - next_target).abs() > 0.01 {
            self.start_val = self.current;
            self.target = next_target;
            self.start_time = Instant::now();
        }
    }

    pub(crate) fn offset_to_zero(&mut self, delta: f32) {
        self.current += delta;
        self.start_val = self.current;
        self.target = 0.0;
        self.start_time = Instant::now();
    }

    pub(crate) fn update(&mut self, now: Instant) -> bool {
        const DURATION_MS: f32 = 180.0;

        if (self.current - self.target).abs() < 0.001 {
            self.current = self.target;
            return false;
        }

        let elapsed = now.duration_since(self.start_time).as_secs_f32() * 1000.0;
        let t = (elapsed / DURATION_MS).clamp(0.0, 1.0);
        let eased = 1.0 - (1.0 - t).powi(3);
        self.current = (self.target - self.start_val).mul_add(eased, self.start_val);

        if t >= 1.0 {
            self.current = self.target;
            false
        } else {
            true
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct ToggleAnimations {
    pub(crate) presence: FloatAnim,
    pub(crate) autostart: FloatAnim,
    pub(crate) listen_btn: FloatAnim,
    pub(crate) timestamps: FloatAnim,
    pub(crate) diagnostics: FloatAnim,
    pub(crate) providers: [FloatAnim; 3],
    pub(crate) provider_y_offsets: [FloatAnim; 3],
}

impl ToggleAnimations {
    pub(crate) fn new(config: &AppConfig, autostart: bool) -> Self {
        Self {
            presence: FloatAnim::new_bool(config.presence_enabled),
            autostart: FloatAnim::new_bool(autostart),
            listen_btn: FloatAnim::new_bool(config.show_listen_button),
            timestamps: FloatAnim::new_bool(config.show_timestamps),
            diagnostics: FloatAnim::new_bool(config.diagnostic_logging),
            providers: [
                FloatAnim::new_bool(config.artwork_providers.first().is_some_and(|r| r.enabled)),
                FloatAnim::new_bool(config.artwork_providers.get(1).is_some_and(|r| r.enabled)),
                FloatAnim::new_bool(config.artwork_providers.get(2).is_some_and(|r| r.enabled)),
            ],
            provider_y_offsets: [FloatAnim::new(0.0); 3],
        }
    }

    pub(crate) fn sync_immediate(&mut self, config: &AppConfig, autostart: bool) {
        self.presence.set_immediate_bool(config.presence_enabled);
        self.autostart.set_immediate_bool(autostart);
        self.listen_btn
            .set_immediate_bool(config.show_listen_button);
        self.timestamps.set_immediate_bool(config.show_timestamps);
        self.diagnostics
            .set_immediate_bool(config.diagnostic_logging);
        for (idx, p) in self.providers.iter_mut().enumerate() {
            p.set_immediate_bool(config.artwork_providers.get(idx).is_some_and(|r| r.enabled));
        }
        for offset in &mut self.provider_y_offsets {
            offset.set_immediate(0.0);
        }
    }

    pub(crate) fn swap_providers(&mut self, a: usize, b: usize) {
        if a >= 3 || b >= 3 || a == b {
            return;
        }
        self.providers.swap(a, b);
        self.provider_y_offsets.swap(a, b);
        let delta = (b as f32 - a as f32) * PROVIDERS_ROW_STRIDE;
        self.provider_y_offsets[a].offset_to_zero(delta);
        self.provider_y_offsets[b].offset_to_zero(-delta);
    }

    pub(crate) fn update_all(&mut self, now: Instant) -> bool {
        let mut animating = false;
        animating |= self.presence.update(now);
        animating |= self.autostart.update(now);
        animating |= self.listen_btn.update(now);
        animating |= self.timestamps.update(now);
        animating |= self.diagnostics.update(now);
        for p in &mut self.providers {
            animating |= p.update(now);
        }
        for offset in &mut self.provider_y_offsets {
            animating |= offset.update(now);
        }
        animating
    }
}

#[derive(Default)]
pub(crate) struct ShowFlyoutAt {
    pub(crate) x: i32,
    pub(crate) y: i32,
    pub(crate) w: i32,
    pub(crate) h: i32,
    pub(crate) invalidate: bool,
    pub(crate) bring_to_front: bool,
}

#[derive(Default)]
pub(crate) struct WindowAction {
    pub(crate) lresult: Option<LRESULT>,
    pub(crate) hide_window: bool,
    pub(crate) show_at: Option<ShowFlyoutAt>,
    pub(crate) focus_window: bool,
    pub(crate) quit_code: Option<i32>,
}

pub(crate) struct FlyoutState {
    pub(crate) hwnd: HWND,
    pub(crate) d2d_factory: ID2D1Factory,
    pub(crate) dwrite_factory: IDWriteFactory,
    pub(crate) geometries: CachedGeometries,
    pub(crate) formats: TextFormats,
    pub(crate) render_resources: Option<RenderResources>,
    pub(crate) config: AppConfig,
    pub(crate) autostart_enabled: bool,
    pub(crate) status_snapshot: Arc<RwLock<UiStatusSnapshot>>,
    pub(crate) event_tx: Sender<AppEvent>,
    pub(crate) running: Arc<AtomicBool>,
    pub(crate) hovered_control: Option<ControlId>,
    pub(crate) focused_control: Option<ControlId>,
    pub(crate) open_dropdown: Option<DropdownKind>,
    pub(crate) dropdown_highlighted: usize,
    pub(crate) progress_timer_active: bool,
    pub(crate) country_state: CountryInputStateMachine,
    pub(crate) discord_app_id_state: DiscordAppIdInputState,
    pub(crate) cursor_blink_start: Instant,
    pub(crate) anims: ToggleAnimations,
    pub(crate) cursor_arrow: HCURSOR,
    pub(crate) cursor_hand: HCURSOR,
    pub(crate) cursor_ibeam: HCURSOR,
    pub(crate) suppressed_tray_reopen_until: Option<Instant>,
    pub(crate) last_error_notice: Option<String>,
    pub(crate) last_error_control: Option<ControlId>,
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    #[test]
    fn country_input_state_machine_validates_and_reverts() {
        let mut sm = CountryInputStateMachine::new(None);
        assert_eq!(sm.text, "");

        assert_eq!(sm.on_char('d'), None);
        assert_eq!(sm.text, "D");
        assert_eq!(sm.on_char('e'), Some(Some("DE".to_owned())));
        assert_eq!(sm.text, "DE");

        assert_eq!(sm.on_backspace(), None);
        assert_eq!(sm.text, "D");

        assert_eq!(sm.on_backspace(), Some(None));
        assert_eq!(sm.text, "");

        assert_eq!(sm.on_char('z'), None);
        assert_eq!(sm.on_char('z'), None);
        assert_eq!(sm.text, "ZZ");

        assert_eq!(sm.on_finalize(Some("DE")), None);
        assert_eq!(sm.text, "DE");

        assert_eq!(sm.on_char('u'), None);
        assert_eq!(sm.text, "U");
        assert_eq!(sm.on_char('s'), Some(Some("US".to_owned())));
        assert_eq!(sm.text, "US");

        sm.on_char('x');
        assert_eq!(sm.text, "X");
        sm.on_escape(Some("US"));
        assert_eq!(sm.text, "US");
    }

    #[test]
    fn discord_app_id_input_state_validates_caps_and_reverts() {
        let mut sm = DiscordAppIdInputState::new(None);
        assert_eq!(sm.text, "");
        assert!(!sm.focused);

        assert!(!sm.on_char('a'));
        assert!(!sm.on_char(' '));
        assert!(!sm.on_char('-'));
        assert_eq!(sm.text, "");

        for digit in "12345678901234567890".chars() {
            assert!(sm.on_char(digit));
        }
        assert_eq!(sm.text, "12345678901234567890");
        assert!(!sm.on_char('9'));
        assert_eq!(sm.text.len(), 20);

        sm.focused = true;
        assert_eq!(
            sm.on_finalize(None),
            Some(Some("12345678901234567890".to_owned()))
        );
        assert!(!sm.focused);

        assert!(sm.on_backspace());
        assert_eq!(sm.text.len(), 19);
        assert!(sm.on_delete());
        assert_eq!(sm.text, "");
        assert!(!sm.on_delete());
        assert!(!sm.on_backspace());

        sm.focused = true;
        assert_eq!(sm.on_finalize(Some("12345678901234567890")), Some(None));
        assert!(!sm.focused);

        for digit in "12345".chars() {
            assert!(sm.on_char(digit));
        }
        sm.focused = true;
        assert_eq!(sm.on_finalize(Some("584458858731405315")), None);
        assert!(!sm.focused);
        assert_eq!(sm.text, "584458858731405315");

        assert!(sm.on_backspace());
        assert!(sm.on_backspace());
        assert_eq!(sm.text, "5844588587314053");
        sm.focused = true;
        assert_eq!(sm.on_finalize(None), None);
        assert_eq!(sm.text, "");

        for digit in "12345678901234567".chars() {
            assert!(sm.on_char(digit));
        }
        assert_eq!(
            sm.on_finalize(None),
            Some(Some("12345678901234567".to_owned()))
        );

        assert!(sm.on_backspace());
        sm.focused = true;
        sm.on_escape(Some("584458858731405315"));
        assert!(!sm.focused);
        assert_eq!(sm.text, "584458858731405315");
    }

    #[test]
    fn toggle_animations_swap_providers_preserves_states_and_slides() {
        let mut config = AppConfig::default();
        config.artwork_providers[0].enabled = false;
        config.artwork_providers[1].enabled = true;
        config.artwork_providers[2].enabled = false;

        let mut anims = ToggleAnimations::new(&config, true);
        assert!((anims.providers[0].current - 0.0).abs() < f32::EPSILON);
        assert!((anims.providers[1].current - 1.0).abs() < f32::EPSILON);
        assert!((anims.timestamps.current - 1.0).abs() < f32::EPSILON);
        assert!((anims.diagnostics.current - 0.0).abs() < f32::EPSILON);

        config.swap_providers(1, 0);
        anims.swap_providers(1, 0);

        assert!((anims.providers[0].current - 1.0).abs() < f32::EPSILON);
        assert!((anims.providers[1].current - 0.0).abs() < f32::EPSILON);

        assert!((anims.provider_y_offsets[0].current - 30.0).abs() < f32::EPSILON);
        assert!((anims.provider_y_offsets[1].current + 30.0).abs() < f32::EPSILON);
        assert!((anims.provider_y_offsets[2].current - 0.0).abs() < f32::EPSILON);

        let end = Instant::now() + Duration::from_millis(250);
        assert!(!anims.update_all(end));
        assert!((anims.provider_y_offsets[0].current - 0.0).abs() < f32::EPSILON);
        assert!((anims.provider_y_offsets[1].current - 0.0).abs() < f32::EPSILON);
    }
}
