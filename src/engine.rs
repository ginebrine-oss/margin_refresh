//! Turns touchpad frames and clicks into section actions. No Win32 calls in here: the engine reads
//! fingers from the tracker and *returns effects* (key presses, brightness, HUD text, ...) that the
//! app carries out after the mouse hook has returned. That keeps it unit-testable without a touchpad.
//!
//! Edges, two ways to start (user's choice):
//!   Press   - one finger rests in an assigned edge, the touchpad is physically clicked, then the finger
//!             slides while held. The click and the drag are hidden from apps.
//!   SlideIn - one finger first appears in the thin outer strip of an assigned edge (it came in from the
//!             laptop body), then moves mostly along the edge within a short window. No click needed.
//!             Fingers born anywhere else, or any multi-finger contact, are ignored until all fingers lift.
//! Each edge can instead need a click (`Settings::needs_click`): then only the Press way starts it.
//! Corners need a physical click unless set to work by touch; 1-3 quick clicks (or taps) pick the action,
//! and holding the click (or the touch) runs the corner's long-press action. A tap is a finger that lands
//! in the corner and lifts again soon, without moving away or clicking.
//! While a slide runs the pointer is frozen and travel along the edge is turned into steps.

use std::collections::HashSet;

use crate::geometry;
use crate::keys;
use crate::settings::{ClickAction, ClickSpec, Section, SectionSettings, Settings, SlideAction, Speed};
use crate::touchpad::tracker::{TouchPoint, TouchTracker};

const INTENT_WINDOW_MS: u64 = 600;
const INTENT_TRAVEL: f32 = 0.03;
/// How long to wait for another click of a multi-click combination.
pub const MULTI_CLICK_MS: u32 = 300;
/// How long a corner must be held down to run its long-press action.
pub const HOLD_MS: u32 = 500;
/// A touch on a corner that works by touch is a tap when it lifts within this time...
const TAP_MAX_MS: u64 = 400;
/// ...without moving further than this (fraction of the touchpad).
const TAP_SLOP: f32 = 0.03;
/// After a corner tap, the click Windows makes for that tap (tap-to-click) arrives within this time.
const TAP_CLICK_MS: u64 = 500;
/// Scroll sends the wheel movement as soon as the finger has moved this many wheel units
/// (120 = one notch). Small enough to look continuous, big enough that a resting finger's
/// sensor noise doesn't make the page shiver. Edge (and Chrome) can sit still for a third of a
/// second when a scroll starts with pieces of about 10 units, then catch up after the finger
/// lifts; from 20 units up they follow at once.
const SCROLL_MIN_UNITS: i32 = 20;
/// Momentum: how far back the finger's speed is measured when it lifts...
const FLICK_WINDOW_MS: u64 = 80;
/// ...the slowest lift (wheel units per ms) that still counts as a flick...
const FLICK_MIN_SPEED: f32 = 0.6;
/// ...how quickly it slows down (the speed halves every this many ms)...
const MOMENTUM_HALF_LIFE_MS: f32 = 300.0;
/// ...and the speed at which it stops.
const MOMENTUM_STOP_SPEED: f32 = 0.05;
/// How often the app calls `momentum_tick` while momentum runs.
pub const MOMENTUM_TICK_MS: u32 = 16;

/// What the engine needs from the outside world.
pub trait Env {
    fn now_ms(&self) -> u64;
    /// Ctrl + Shift held: fine steps.
    fn fine_held(&self) -> bool;
}

/// Something for the app to do. Effects come out in the order they must run.
#[derive(Clone, PartialEq, Debug)]
pub enum Effect {
    Tap { vk: u16, times: u32 },
    Combo { vk: u16, mods: Vec<u16>, times: u32 },
    CtrlWheel(i32),
    /// Scroll the window under the pointer by `units` (120 = one wheel notch). Positive = up / right.
    Wheel { units: i32, horizontal: bool },
    /// Press (`up: false`) or release a key and leave it that way.
    Hold { vk: u16, up: bool },
    BrightnessRefresh,
    /// Move brightness by this many percent, then show it in the HUD.
    BrightnessNudge(i32),
    HudText(String),
    HideHud(u32),
    RunClick(ClickSpec),
    /// (Re)start the multi-click timer; the app calls `Engine::click_timer_fired` when it expires.
    StartClickTimer,
    StopClickTimer,
    /// (Re)start the long-press timer; the app calls `Engine::hold_timer_fired` when it expires.
    StartHoldTimer,
    StopHoldTimer,
    /// Call `Engine::momentum_tick` every `MOMENTUM_TICK_MS` until `StopMomentumTimer`.
    StartMomentumTimer,
    StopMomentumTimer,
}

struct Run {
    section: Section,
    /// The settings of the edge, or of the half the slide started in when the edge is split.
    cfg: SectionSettings,
    action: SlideAction,
    finger_id: i32,
    origin: f32,
    from_press: bool,
    steps: i32,
    /// Scroll: (time, exact wheel units so far) for the last moments, to measure a flick's speed.
    samples: Vec<(u64, f32)>,
}

/// A flicked Scroll slide that keeps going after the finger lifted, slowing down.
struct Momentum {
    /// Wheel units per ms, with the direction.
    speed: f32,
    horizontal: bool,
    last_ms: u64,
    /// Units not sent yet.
    rest: f32,
}

struct Candidate {
    section: Section,
    finger_id: i32,
    born_at: u64,
}

/// A finger resting on a corner that works by touch.
struct CornerTouch {
    corner: Section,
    finger_id: i32,
    born_at: u64,
    /// Its long-press action already ran, so lifting it is not a tap.
    held: bool,
}

#[derive(Default)]
pub struct Engine {
    run: Option<Run>,
    candidate: Option<Candidate>,
    ignored: HashSet<i32>,
    multi_finger_seen: bool,
    holding_click: bool,
    /// Modifiers kept down for the current slide (Alt for an Alt+Tab switcher).
    held_keys: Vec<u16>,
    pressed_corner: Option<Section>,
    /// The pressed corner's long-press timer is running.
    hold_armed: bool,
    click_corner: Option<Section>,
    click_count: u32,
    touch: Option<CornerTouch>,
    momentum: Option<Momentum>,
    /// The finger last checked for starting a corner touch, so each finger is judged once while it's down.
    touch_judged: Option<i32>,
    /// Corner taps whose tap-to-click hasn't arrived yet, and until when it may arrive.
    taps_to_swallow: u32,
    swallow_until: u64,
    effects: Vec<Effect>,
}

impl Engine {
    pub fn new() -> Self {
        Self::default()
    }

    /// Effects produced since the last call, in order.
    pub fn take_effects(&mut self) -> Vec<Effect> {
        std::mem::take(&mut self.effects)
    }

    /// While true the mouse hook drops pointer movement.
    pub fn freeze_pointer(&self) -> bool {
        self.run.is_some()
    }

    pub fn is_sliding(&self) -> bool {
        self.run.is_some()
    }

    /// No slide running and no click held or waiting for more clicks: the settings can change.
    pub fn is_idle(&self) -> bool {
        !self.is_sliding() && !self.holding_click && self.click_corner.is_none() && self.touch.is_none()
    }

    // ---------------- touch frames ----------------

    /// Call after every complete touch frame.
    pub fn on_frame(&mut self, tracker: &TouchTracker, st: &Settings, env: &dyn Env) {
        let fingers = tracker.snapshot();
        if !fingers.is_empty() && self.momentum.is_some() {
            self.stop_momentum(); // touching the pad stops it, like on a phone
        }
        if fingers.is_empty() {
            self.multi_finger_seen = false;
            self.ignored.clear();
            self.candidate = None;
            self.touch_judged = None; // touchpads reuse contact ids, so the next finger may have the same one
        } else if fingers.len() > 1 {
            self.multi_finger_seen = true;
            self.candidate = None;
        }

        if self.run.is_some() {
            self.follow(fingers, st, env);
        } else if st.enabled {
            self.watch(fingers, st, env); // only edges that work by touch qualify, see `entry_edge`
            self.watch_corner(fingers, st, env);
        }
    }

    /// Corners that work by touch: a tap counts like a click, a still touch held long enough runs the
    /// long-press action.
    fn watch_corner(&mut self, fingers: &[TouchPoint], st: &Settings, env: &dyn Env) {
        let now = env.now_ms();
        if let Some(t) = &self.touch {
            let finger = fingers.iter().find(|f| f.id == t.finger_id);
            let lifted = finger.is_none();
            let left = finger.is_some_and(|f| {
                geometry::hit(f.current, st) != Some(t.corner)
                    || (f.current.x - f.start.x).hypot(f.current.y - f.start.y) > TAP_SLOP
            });
            if fingers.len() > 1 || self.multi_finger_seen || left {
                self.touch = None;
                self.disarm_hold();
                self.finish_clicks(st); // taps waiting for this one are final now
                return;
            }
            if !lifted {
                return;
            }
            let t = self.touch.take().expect("checked above");
            self.disarm_hold();
            if !t.held && now.saturating_sub(t.born_at) <= TAP_MAX_MS {
                crate::debug!("{:?} tapped", t.corner);
                self.taps_to_swallow += 1;
                self.swallow_until = now + TAP_CLICK_MS;
                self.count_click(t.corner, st);
            } else {
                self.finish_clicks(st);
            }
            return;
        }

        if fingers.len() != 1 || self.multi_finger_seen || self.holding_click {
            return;
        }
        let f = fingers[0];
        if self.touch_judged == Some(f.id) {
            return;
        }
        self.touch_judged = Some(f.id);
        let Some(corner) = geometry::hit(f.start, st) else { return };
        if !corner.is_corner() || st.needs_click(corner) || !geometry::is_assigned(corner, st) {
            return;
        }
        self.touch = Some(CornerTouch { corner, finger_id: f.id, born_at: now, held: false });
        if self.click_corner == Some(corner) {
            // the next tap of a multi-tap: wait for it to lift instead of timing out meanwhile
            self.effects.push(Effect::StopClickTimer);
        }
        if !st.section(corner).long_press.is_unset() && self.click_corner != Some(corner) {
            self.hold_armed = true;
            self.effects.push(Effect::StartHoldTimer);
        }
    }

    /// Slide-in mode: look for a finger that entered from outside and then moves along the edge.
    fn watch(&mut self, fingers: &[TouchPoint], st: &Settings, env: &dyn Env) {
        if fingers.len() != 1 || self.multi_finger_seen {
            return;
        }
        let f = fingers[0];
        if self.ignored.contains(&f.id) {
            return;
        }
        let now = env.now_ms();

        let same_finger = matches!(&self.candidate, Some(c) if c.finger_id == f.id);
        if !same_finger {
            // Judge each finger once, by where it first touched down.
            match geometry::entry_edge(f.start, st) {
                Some(edge) => self.candidate = Some(Candidate { section: edge, finger_id: f.id, born_at: now }),
                None => {
                    self.ignored.insert(f.id);
                }
            }
            return;
        }

        let (s, born_at) = {
            let c = self.candidate.as_ref().expect("candidate checked above");
            (c.section, c.born_at)
        };
        let along = (geometry::along(s, f.current) - geometry::along(s, f.start)).abs();
        let inward = geometry::inward(s, f.start, f.current).max(0.0);
        let too_late = now.saturating_sub(born_at) > INTENT_WINDOW_MS;
        if too_late || !geometry::in_corridor(s, f.current, st) || (along >= INTENT_TRAVEL && along < inward * 0.6) {
            // wandered inward, went diagonal, or hesitated: it's normal pointer use
            self.ignored.insert(f.id);
            self.candidate = None;
            return;
        }
        if along >= INTENT_TRAVEL {
            self.candidate = None;
            self.start(s, f, false, st);
        }
    }

    /// Starts a slide on edge `s`, with the settings of the half the finger is in. Returns false
    /// when that half does nothing.
    fn start(&mut self, s: Section, f: TouchPoint, from_press: bool, st: &Settings) -> bool {
        // slide-in: the half it came in on; press: where it rests when the touchpad clicks
        let at = if from_press { f.current } else { f.start };
        let cfg = geometry::edge_settings(s, at, st).clone();
        let action = cfg.slide;
        if action == SlideAction::Off {
            return false;
        }
        self.run = Some(Run {
            section: s,
            cfg,
            action,
            finger_id: f.id,
            origin: geometry::along(s, f.current),
            from_press,
            steps: 0,
            samples: Vec::new(),
        });
        if action == SlideAction::Brightness {
            self.effects.push(Effect::BrightnessRefresh);
        }
        crate::debug!("slide start {s:?} -> {action:?} ({})", if from_press { "press" } else { "slide-in" });
        true
    }

    fn follow(&mut self, fingers: &[TouchPoint], st: &Settings, env: &dyn Env) {
        let Some(run) = &self.run else { return };
        if fingers.len() > 1 {
            self.stop();
            return;
        }
        let Some(finger) = fingers.iter().find(|x| x.id == run.finger_id) else {
            self.flick(env); // the finger lifted
            self.stop();
            return;
        };
        let p = finger.current;
        if !geometry::in_corridor(run.section, p, st) {
            self.ignored.insert(run.finger_id);
            self.stop();
            return;
        }

        let travel = geometry::along(run.section, p) - run.origin;
        if run.action == SlideAction::Scroll {
            // Scroll follows the finger every frame instead of in steps: one notch per normal step of
            // travel, sent in small pieces. `steps` counts the wheel units sent so far.
            // Fine mode doesn't apply: Ctrl+Shift held would turn the wheel into zoom or sideways scrolling.
            let sign = if run.cfg.reverse { -1.0 } else { 1.0 };
            let exact = sign * travel * 120.0 / step_size(run.action, st);
            let now = env.now_ms();
            let horizontal = !run.section.is_vertical();
            let Some(run) = &mut self.run else { return };
            run.samples.push((now, exact));
            run.samples.retain(|&(t, _)| now.saturating_sub(t) <= FLICK_WINDOW_MS);
            let target = exact as i32;
            let units = target - run.steps;
            if units.abs() < SCROLL_MIN_UNITS {
                return;
            }
            run.steps = target;
            self.effects.push(Effect::Wheel { units, horizontal });
            return;
        }
        let target = (travel / step_size(run.action, st)) as i32; // truncates toward zero, like the C# cast
        let delta = target - run.steps;
        if delta == 0 {
            return;
        }
        let (cfg, action) = (run.cfg.clone(), run.action);
        if let Some(run) = &mut self.run {
            run.steps = target;
        }
        self.perform(&cfg, action, delta, target, env);
    }

    fn perform(&mut self, cfg: &SectionSettings, action: SlideAction, delta: i32, total: i32, env: &dyn Env) {
        let fine = env.fine_held();
        let n = delta.unsigned_abs();
        let forward = delta > 0;
        match action {
            SlideAction::Off => {}
            SlideAction::Volume => self.effects.push(Effect::Tap {
                vk: if forward { keys::VOLUME_UP } else { keys::VOLUME_DOWN },
                times: n * if fine { 1 } else { 2 },
            }),
            SlideAction::Brightness => {
                self.effects.push(Effect::BrightnessNudge(delta * if fine { 1 } else { 5 }));
            }
            SlideAction::Seek => {
                self.effects.push(Effect::Tap { vk: if forward { keys::RIGHT } else { keys::LEFT }, times: n });
                let label = if total >= 0 {
                    format!("\u{23E9}  +{}s", total * 5)
                } else {
                    format!("\u{23EA}  \u{2212}{}s", -total * 5)
                };
                self.effects.push(Effect::HudText(label));
            }
            SlideAction::Scroll => {} // follows the finger in `follow`, not in steps
            SlideAction::Zoom => {
                self.effects.push(Effect::CtrlWheel(if forward { n as i32 } else { -(n as i32) }));
            }
            SlideAction::Tracks => self.effects.push(Effect::Tap {
                vk: if forward { keys::MEDIA_NEXT } else { keys::MEDIA_PREV },
                times: n,
            }),
            SlideAction::Tabs => {
                // Hold Alt for the whole slide so the Alt+Tab switcher stays open; stop() releases it.
                self.hold_keys(&[keys::ALT]);
                self.effects.push(Effect::Combo {
                    vk: keys::TAB,
                    mods: if forward { vec![] } else { vec![keys::SHIFT] },
                    times: n,
                });
            }
            SlideAction::Custom => self.send_custom(cfg, forward, n),
            SlideAction::Desktops => self.effects.push(Effect::Combo {
                vk: if forward { keys::RIGHT } else { keys::LEFT },
                mods: vec![keys::CTRL, keys::WIN],
                times: n,
            }),
        }
    }

    /// Presses the modifiers that stay down until the slide ends.
    fn hold_keys(&mut self, keys: &[u16]) {
        for &k in keys {
            if self.held_keys.contains(&k) {
                continue;
            }
            self.effects.push(Effect::Hold { vk: k, up: false });
            self.held_keys.push(k);
        }
    }

    fn release_held_keys(&mut self) {
        for &k in self.held_keys.iter().rev() {
            self.effects.push(Effect::Hold { vk: k, up: true });
        }
        self.held_keys.clear();
    }

    /// Custom keys: sends the user's shortcut for this direction `n` times.
    fn send_custom(&mut self, cfg: &SectionSettings, forward: bool, n: u32) {
        let (this, other) = if forward { (&cfg.forward, &cfg.back) } else { (&cfg.back, &cfg.forward) };
        let Some((key, mut mods)) = this.as_deref().and_then(keys::parse_shortcut) else {
            self.effects.push(Effect::HudText("Set a shortcut for this direction in Margin".into()));
            return;
        };
        if cfg.hold_modifiers {
            // Hold the modifiers both directions share; only the rest are pressed per step.
            let other_mods = other.as_deref().and_then(keys::parse_shortcut).map(|(_, m)| m).unwrap_or_default();
            let shared: Vec<u16> = mods.iter().copied().filter(|m| other_mods.contains(m)).collect();
            self.hold_keys(&shared);
            mods.retain(|m| !shared.contains(m));
        }
        self.effects.push(Effect::Combo { vk: key, mods, times: n });
    }

    /// The finger lifted off a Scroll slide: if it was still moving fast, keep scrolling.
    fn flick(&mut self, env: &dyn Env) {
        let Some(run) = &self.run else { return };
        if run.action != SlideAction::Scroll || run.cfg.momentum == Some(false) {
            return;
        }
        let now = env.now_ms();
        let (Some(&(t0, u0)), Some(&(t1, u1))) = (run.samples.first(), run.samples.last()) else { return };
        // the finger must still have been moving at the end, over a long enough stretch to measure
        if now.saturating_sub(t1) > FLICK_WINDOW_MS / 2 || t1.saturating_sub(t0) < 15 {
            return;
        }
        let speed = (u1 - u0) / (t1 - t0) as f32;
        if speed.abs() < FLICK_MIN_SPEED {
            return;
        }
        crate::debug!("scroll flick: {speed:.2} units/ms");
        self.momentum = Some(Momentum { speed, horizontal: !run.section.is_vertical(), last_ms: now, rest: 0.0 });
        self.effects.push(Effect::StartMomentumTimer);
    }

    /// Momentum timer: scroll a little further and slow down; stops by itself.
    pub fn momentum_tick(&mut self, env: &dyn Env) {
        let Some(m) = &mut self.momentum else {
            self.effects.push(Effect::StopMomentumTimer);
            return;
        };
        let now = env.now_ms();
        let dt = now.saturating_sub(m.last_ms).min(50) as f32;
        m.last_ms = now;
        m.speed *= 0.5f32.powf(dt / MOMENTUM_HALF_LIFE_MS);
        m.rest += m.speed * dt;
        if m.rest.abs() >= SCROLL_MIN_UNITS as f32 {
            let units = m.rest as i32;
            m.rest -= units as f32;
            let horizontal = m.horizontal;
            self.effects.push(Effect::Wheel { units, horizontal });
        }
        if self.momentum.as_ref().is_some_and(|m| m.speed.abs() < MOMENTUM_STOP_SPEED) {
            self.stop_momentum();
        }
    }

    fn stop_momentum(&mut self) {
        if self.momentum.take().is_some() {
            self.effects.push(Effect::StopMomentumTimer);
        }
    }

    fn stop(&mut self) {
        let Some(run) = self.run.take() else { return };
        crate::debug!("slide end {:?} after {} steps", run.section, run.steps);
        if matches!(run.action, SlideAction::Tabs | SlideAction::Custom) {
            self.release_held_keys();
        }
        if matches!(run.action, SlideAction::Brightness | SlideAction::Seek)
            || (cfg!(windows) && run.action == SlideAction::Volume)
        {
            self.effects.push(Effect::HideHud(700));
        }
    }

    // ---------------- clicks (from the mouse hook) ----------------

    /// Returns true when the click belongs to Margin and must be hidden from apps.
    pub fn mouse_down(&mut self, tracker: &TouchTracker, st: &Settings, env: &dyn Env) -> bool {
        if self.holding_click {
            crate::log::info("button-up was lost, clearing stale click");
            self.holding_click = false;
            self.pressed_corner = None;
            self.disarm_hold();
        }
        if !st.enabled {
            return false;
        }

        // The click Windows makes for a corner tap (no button bit: it isn't a real press).
        if self.taps_to_swallow > 0 {
            if env.now_ms() > self.swallow_until {
                self.taps_to_swallow = 0;
            } else if !(tracker.device_has_button && tracker.button_down) {
                self.taps_to_swallow -= 1;
                self.holding_click = true;
                crate::debug!("swallow the tap's click");
                return true;
            }
        }

        // A click during a slide-in run is part of the gesture.
        if self.run.is_some() {
            self.holding_click = true;
            return true;
        }

        // Tap-to-click has no button bit and comes after the finger lifts, so it never qualifies.
        if tracker.device_has_button && !tracker.button_down {
            return false;
        }
        let fingers = tracker.snapshot();
        if fingers.len() != 1 {
            return false;
        }
        let f = fingers[0];
        let Some(s) = geometry::hit(f.start, st) else { return false };
        if geometry::hit(f.current, st) != Some(s) || !geometry::is_assigned(s, st) {
            return false;
        }

        if s.is_corner() {
            self.touch = None; // a real press: it counts as a click, not as a tap
            self.pressed_corner = Some(s);
            // Holding starts the long-press timer, unless this corner is in the middle of a multi-click.
            if !st.section(s).long_press.is_unset() && self.click_corner != Some(s) {
                self.hold_armed = true;
                self.effects.push(Effect::StartHoldTimer);
            }
        } else {
            if !st.needs_click(s) || !self.start(s, f, true, st) {
                return false; // works by touch, or the half under the finger does nothing
            }
        }
        self.holding_click = true;
        true
    }

    pub fn mouse_up(&mut self, st: &Settings) {
        if !self.holding_click {
            return;
        }
        self.holding_click = false;
        if matches!(&self.run, Some(r) if r.from_press) {
            self.stop();
        }
        self.disarm_hold();
        if let Some(corner) = self.pressed_corner.take() {
            self.count_click(corner, st);
        }
    }

    pub fn reset(&mut self) {
        self.stop();
        self.candidate = None;
        self.holding_click = false;
        self.pressed_corner = None;
        self.touch = None;
        self.taps_to_swallow = 0;
        self.disarm_hold();
        self.stop_momentum();
    }

    fn disarm_hold(&mut self) {
        if std::mem::take(&mut self.hold_armed) {
            self.effects.push(Effect::StopHoldTimer);
        }
    }

    /// The long-press timer expired: if the corner is still held, run its long-press action.
    pub fn hold_timer_fired(&mut self, st: &Settings) {
        if !std::mem::take(&mut self.hold_armed) {
            return;
        }
        let corner = if self.holding_click {
            self.pressed_corner
        } else {
            self.touch.as_ref().filter(|t| !t.held).map(|t| t.corner)
        };
        let Some(corner) = corner else { return };
        if self.click_corner.is_some() {
            self.finish_clicks(st); // another corner's clicks are final now
        }
        // The release (or lift) that follows is part of this hold, not a click.
        self.pressed_corner = None;
        if let Some(t) = &mut self.touch {
            t.held = true;
        }
        let spec = st.section(corner).long_press.clone();
        if !spec.is_unset() {
            crate::debug!("{corner:?} held -> {:?}", spec.action);
            self.effects.push(Effect::RunClick(spec));
        }
    }

    fn count_click(&mut self, corner: Section, st: &Settings) {
        if self.click_corner.is_some_and(|c| c != corner) {
            // Another corner is still waiting for a possible next click: its clicks are final now.
            self.finish_clicks(st);
        }
        if self.click_corner != Some(corner) {
            self.click_count = 0;
        }
        self.click_corner = Some(corner);
        self.click_count += 1;
        self.effects.push(Effect::StopClickTimer);

        let clicks = &st.section(corner).clicks;
        let last = clicks.iter().rposition(|c| c.action != ClickAction::None).map_or(0, |i| i + 1);
        if self.click_count as usize >= last {
            self.finish_clicks(st); // no longer combination to wait for
        } else {
            self.effects.push(Effect::StartClickTimer);
        }
    }

    /// The multi-click timer expired: run whatever the clicks so far select.
    pub fn click_timer_fired(&mut self, st: &Settings) {
        self.finish_clicks(st);
    }

    fn finish_clicks(&mut self, st: &Settings) {
        self.effects.push(Effect::StopClickTimer);
        let Some(corner) = self.click_corner.take() else { return };
        let count = std::mem::take(&mut self.click_count) as usize;
        let clicks = &st.section(corner).clicks;
        if count < 1 || count > clicks.len() || clicks[count - 1].action == ClickAction::None {
            return;
        }
        crate::debug!("{corner:?} x{count} -> {:?}", clicks[count - 1].action);
        self.effects.push(Effect::RunClick(clicks[count - 1].clone()));
    }
}

fn step_size(a: SlideAction, st: &Settings) -> f32 {
    let base = match st.speed {
        Speed::Slow => 0.06,
        Speed::Fast => 0.03,
        Speed::Medium => 0.042,
    };
    // Discrete actions (tabs, tracks, desktops, custom keys) get bigger steps so one swipe doesn't overshoot.
    if matches!(a, SlideAction::Tabs | SlideAction::Tracks | SlideAction::Desktops | SlideAction::Custom) {
        base * 2.5
    } else {
        base
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::Activation;
    use std::cell::Cell;

    struct FakeEnv {
        now: Cell<u64>,
        fine: Cell<bool>,
    }

    impl FakeEnv {
        fn new() -> Self {
            FakeEnv { now: Cell::new(1_000), fine: Cell::new(false) }
        }
        fn advance(&self, ms: u64) {
            self.now.set(self.now.get() + ms);
        }
    }

    impl Env for FakeEnv {
        fn now_ms(&self) -> u64 {
            self.now.get()
        }
        fn fine_held(&self) -> bool {
            self.fine.get()
        }
    }

    struct Rig {
        engine: Engine,
        tracker: TouchTracker,
        st: Settings,
        env: FakeEnv,
    }

    impl Rig {
        fn new() -> Self {
            Rig { engine: Engine::new(), tracker: TouchTracker::new(), st: Settings::default(), env: FakeEnv::new() }
        }

        fn frame(&mut self, fingers: &[(i32, f32, f32)]) {
            self.tracker.commit(fingers, false);
            self.engine.on_frame(&self.tracker, &self.st, &self.env);
        }

        fn lift(&mut self) {
            self.frame(&[]);
        }

        fn fx(&mut self) -> Vec<Effect> {
            self.engine.take_effects()
        }
    }

    // --- slide-in ------------------------------------------------------------------------

    #[test]
    fn slide_in_on_left_edge_turns_travel_into_volume_steps() {
        let mut r = Rig::new(); // left = volume, medium speed -> 0.042 per step
        r.frame(&[(1, 0.01, 0.50)]); // born in the entry strip
        r.frame(&[(1, 0.01, 0.52)]); // 0.02 along: not yet
        assert!(!r.engine.freeze_pointer());
        r.frame(&[(1, 0.01, 0.54)]); // 0.04 along: slide starts, origin 0.54
        assert!(r.engine.freeze_pointer());
        assert!(r.fx().is_empty());
        r.frame(&[(1, 0.01, 0.63)]); // 0.09 travel = 2 steps
        assert_eq!(r.fx(), vec![Effect::Tap { vk: keys::VOLUME_UP, times: 4 }]); // 2 steps x 2 key presses
        r.frame(&[(1, 0.01, 0.55)]); // back down to about 0 steps
        assert_eq!(r.fx(), vec![Effect::Tap { vk: keys::VOLUME_DOWN, times: 4 }]);
    }

    #[cfg(windows)]
    #[test]
    fn volume_hud_hides_after_lift() {
        let mut r = Rig::new();

        r.frame(&[(1, 0.01, 0.50)]);
        r.frame(&[(1, 0.01, 0.54)]);
        r.frame(&[(1, 0.01, 0.63)]);

        assert_eq!(
            r.fx(),
            vec![Effect::Tap {
                vk: keys::VOLUME_UP,
                times: 4,
            }]
        );

        r.lift();

        assert_eq!(r.fx(), vec![Effect::HideHud(700)]);
    }

    #[test]
    fn fine_modifiers_halve_volume_presses() {
        let mut r = Rig::new();
        r.env.fine.set(true);
        r.frame(&[(1, 0.01, 0.50)]);
        r.frame(&[(1, 0.01, 0.54)]);
        r.frame(&[(1, 0.01, 0.60)]); // 0.06 travel = 1 step
        assert_eq!(r.fx(), vec![Effect::Tap { vk: keys::VOLUME_UP, times: 1 }]);
    }

    #[test]
    fn speed_changes_step_size() {
        let mut r = Rig::new();
        r.st.speed = Speed::Slow; // 0.06 per step
        r.frame(&[(1, 0.01, 0.50)]);
        r.frame(&[(1, 0.01, 0.54)]);
        r.frame(&[(1, 0.01, 0.59)]); // 0.05: under one slow step
        assert!(r.fx().is_empty());
        r.frame(&[(1, 0.01, 0.61)]); // 0.07: one step
        assert_eq!(r.fx().len(), 1);
    }

    #[test]
    fn finger_that_lands_inside_the_pad_never_triggers() {
        let mut r = Rig::new();
        r.frame(&[(1, 0.20, 0.50)]);
        r.frame(&[(1, 0.05, 0.50)]); // drifts onto the edge
        r.frame(&[(1, 0.05, 0.70)]);
        r.frame(&[(1, 0.05, 0.90)]);
        assert!(!r.engine.freeze_pointer());
        assert!(r.fx().is_empty());
    }

    #[test]
    fn two_finger_contact_is_ignored_until_everything_lifts() {
        let mut r = Rig::new();
        r.frame(&[(1, 0.01, 0.50), (2, 0.60, 0.50)]);
        r.frame(&[(1, 0.01, 0.56)]);
        r.frame(&[(1, 0.01, 0.62)]);
        assert!(!r.engine.freeze_pointer());
        r.lift();
        r.frame(&[(3, 0.01, 0.50)]);
        r.frame(&[(3, 0.01, 0.54)]);
        assert!(r.engine.freeze_pointer(), "a fresh single finger works again");
    }

    #[test]
    fn hesitating_longer_than_the_intent_window_is_normal_pointer_use() {
        let mut r = Rig::new();
        r.frame(&[(1, 0.01, 0.50)]);
        r.env.advance(700);
        r.frame(&[(1, 0.01, 0.60)]);
        assert!(!r.engine.freeze_pointer());
    }

    #[test]
    fn diagonal_movement_is_not_a_slide() {
        let mut r = Rig::new();
        r.frame(&[(1, 0.01, 0.50)]);
        r.frame(&[(1, 0.12, 0.54)]); // mostly inward
        assert!(!r.engine.freeze_pointer());
    }

    #[test]
    fn leaving_the_corridor_ends_the_slide_and_the_finger_is_ignored() {
        let mut r = Rig::new();
        r.frame(&[(1, 0.01, 0.50)]);
        r.frame(&[(1, 0.01, 0.54)]);
        assert!(r.engine.freeze_pointer());
        r.frame(&[(1, 0.40, 0.60)]);
        assert!(!r.engine.freeze_pointer());
        r.frame(&[(1, 0.01, 0.70)]); // same finger returning does not restart
        assert!(!r.engine.freeze_pointer());
    }

    #[test]
    fn lifting_the_finger_ends_the_slide() {
        let mut r = Rig::new();
        r.frame(&[(1, 0.01, 0.50)]);
        r.frame(&[(1, 0.01, 0.54)]);
        r.lift();
        assert!(!r.engine.freeze_pointer());
    }

    #[test]
    fn unassigned_edge_is_a_normal_touchpad() {
        let mut r = Rig::new();
        r.st.section_mut(Section::Left).slide = SlideAction::Off;
        r.frame(&[(1, 0.01, 0.50)]);
        r.frame(&[(1, 0.01, 0.60)]);
        assert!(!r.engine.freeze_pointer());
    }

    #[test]
    fn disabled_margin_does_nothing() {
        let mut r = Rig::new();
        r.st.enabled = false;
        r.frame(&[(1, 0.01, 0.50)]);
        r.frame(&[(1, 0.01, 0.60)]);
        assert!(!r.engine.freeze_pointer());
        assert!(!r.engine.mouse_down(&r.tracker, &r.st, &r.env));
    }

    // --- actions -------------------------------------------------------------------------

    fn slide_right_edge(r: &mut Rig, to: f32) {
        r.frame(&[(1, 0.99, 0.50)]);
        r.frame(&[(1, 0.99, 0.54)]);
        r.frame(&[(1, 0.99, to)]);
    }

    #[test]
    fn brightness_refreshes_then_nudges_five_percent_per_step() {
        let mut r = Rig::new(); // right = brightness
        r.frame(&[(1, 0.99, 0.50)]);
        r.frame(&[(1, 0.99, 0.54)]);
        assert_eq!(r.fx(), vec![Effect::BrightnessRefresh]);
        r.frame(&[(1, 0.99, 0.63)]);
        assert_eq!(r.fx(), vec![Effect::BrightnessNudge(10)]);
        r.lift();
        assert_eq!(r.fx(), vec![Effect::HideHud(700)]);
    }

    #[test]
    fn fine_brightness_is_one_percent_per_step() {
        let mut r = Rig::new();
        r.env.fine.set(true);
        slide_right_edge(&mut r, 0.63);
        assert_eq!(r.fx(), vec![Effect::BrightnessRefresh, Effect::BrightnessNudge(2)]);
    }

    #[test]
    fn seek_sends_arrows_and_shows_seconds() {
        let mut r = Rig::new();
        r.st.section_mut(Section::Right).slide = SlideAction::Seek;
        slide_right_edge(&mut r, 0.63);
        assert_eq!(
            r.fx(),
            vec![
                Effect::Tap { vk: keys::RIGHT, times: 2 },
                Effect::HudText("\u{23E9}  +10s".into()),
            ]
        );
        r.frame(&[(1, 0.99, 0.40)]); // far back: negative total
        let fx = r.fx();
        assert!(matches!(fx[0], Effect::Tap { vk: keys::LEFT, .. }));
        assert!(matches!(&fx[1], Effect::HudText(t) if t.contains('\u{2212}')));
    }

    #[test]
    fn scroll_follows_the_finger_up_and_down() {
        let mut r = Rig::new();
        r.st.section_mut(Section::Right).slide = SlideAction::Scroll;
        slide_right_edge(&mut r, 0.63); // 0.09 up, 120 units per 0.042: about 257
        assert!(matches!(r.fx()[..], [Effect::Wheel { units: 250..=260, horizontal: false }]));
        r.frame(&[(1, 0.99, 0.635)]); // a tiny bit more: waits until it adds up to a piece
        assert_eq!(r.fx(), vec![]);
        r.frame(&[(1, 0.99, 0.64)]); // a little more: a small piece, not a whole step
        assert!(matches!(r.fx()[..], [Effect::Wheel { units: 20..=40, horizontal: false }]));
        r.frame(&[(1, 0.99, 0.50)]); // back down past the start
        assert!(matches!(r.fx()[..], [Effect::Wheel { units, horizontal: false }] if units < 0));
    }

    #[test]
    fn scroll_ignores_a_resting_fingers_jitter() {
        let mut r = Rig::new();
        r.st.section_mut(Section::Right).slide = SlideAction::Scroll;
        slide_right_edge(&mut r, 0.63);
        r.fx();
        for y in [0.6305, 0.6298, 0.6302, 0.6299] {
            r.frame(&[(1, 0.99, y)]);
        }
        assert_eq!(r.fx(), vec![]);
    }

    /// Slides in on the right edge and moves up `per_frame` every 8 ms for `frames` frames.
    fn flick_right_edge(r: &mut Rig, per_frame: f32, frames: usize) {
        r.frame(&[(1, 0.99, 0.30)]);
        r.env.advance(8);
        r.frame(&[(1, 0.99, 0.34)]);
        let mut y = 0.34;
        for _ in 0..frames {
            r.env.advance(8);
            y += per_frame;
            r.frame(&[(1, 0.99, y)]);
        }
    }

    fn wheel_total(fx: &[Effect]) -> i32 {
        fx.iter().map(|e| if let Effect::Wheel { units, .. } = e { *units } else { 0 }).sum()
    }

    #[test]
    fn a_flick_keeps_scrolling_slower_and_slower_then_stops() {
        let mut r = Rig::new();
        r.st.section_mut(Section::Right).slide = SlideAction::Scroll;
        flick_right_edge(&mut r, 0.02, 10); // fast: about 7 units per ms
        r.fx();
        r.env.advance(8);
        r.lift();
        assert!(r.fx().contains(&Effect::StartMomentumTimer));
        let mut pieces = Vec::new();
        let mut stopped = false;
        for _ in 0..400 {
            r.env.advance(MOMENTUM_TICK_MS as u64);
            r.engine.momentum_tick(&r.env);
            for e in r.fx() {
                match e {
                    Effect::Wheel { units, horizontal: false } => pieces.push(units),
                    Effect::StopMomentumTimer => stopped = true,
                    other => panic!("unexpected {other:?}"),
                }
            }
            if stopped {
                break;
            }
        }
        assert!(stopped, "momentum ends by itself");
        assert!(pieces.len() > 10 && pieces.iter().all(|&u| u > 0), "{pieces:?}");
        assert!(pieces[0] > *pieces.last().unwrap(), "slows down: {pieces:?}");
    }

    #[test]
    fn a_slow_lift_a_stop_before_lifting_or_momentum_off_gives_no_momentum() {
        let mut r = Rig::new();
        r.st.section_mut(Section::Right).slide = SlideAction::Scroll;
        flick_right_edge(&mut r, 0.001, 10); // slow
        r.lift();
        assert!(!r.fx().contains(&Effect::StartMomentumTimer));

        flick_right_edge(&mut r, 0.02, 10); // fast, then rest still before lifting
        r.env.advance(150);
        r.frame(&[(1, 0.99, 0.54)]);
        r.lift();
        assert!(!r.fx().contains(&Effect::StartMomentumTimer));

        r.st.section_mut(Section::Right).momentum = Some(false);
        flick_right_edge(&mut r, 0.02, 10);
        r.env.advance(8);
        r.lift();
        assert!(!r.fx().contains(&Effect::StartMomentumTimer));
    }

    #[test]
    fn touching_the_pad_stops_momentum() {
        let mut r = Rig::new();
        r.st.section_mut(Section::Right).slide = SlideAction::Scroll;
        flick_right_edge(&mut r, 0.02, 10);
        r.env.advance(8);
        r.lift();
        r.fx();
        r.frame(&[(2, 0.5, 0.5)]);
        assert!(r.fx().contains(&Effect::StopMomentumTimer));
        r.engine.momentum_tick(&r.env);
        assert_eq!(wheel_total(&r.fx()), 0);
    }

    #[test]
    fn reverse_scrolls_the_other_way_and_so_does_its_momentum() {
        let mut r = Rig::new();
        let v = r.st.section_mut(Section::Right);
        v.slide = SlideAction::Scroll;
        v.reverse = true;
        flick_right_edge(&mut r, 0.02, 10); // finger moves up
        assert!(wheel_total(&r.fx()) < 0, "up scrolls down");
        r.env.advance(8);
        r.lift();
        r.fx();
        r.env.advance(MOMENTUM_TICK_MS as u64 * 3);
        r.engine.momentum_tick(&r.env);
        assert!(wheel_total(&r.fx()) < 0);
    }

    #[test]
    fn scroll_on_a_horizontal_edge_scrolls_sideways_and_ignores_fine() {
        let mut r = Rig::new();
        r.st.section_mut(Section::Bottom).slide = SlideAction::Scroll;
        r.env.fine.set(true);
        r.frame(&[(1, 0.50, 0.01)]);
        r.frame(&[(1, 0.54, 0.01)]);
        r.frame(&[(1, 0.63, 0.01)]);
        assert!(matches!(r.fx()[..], [Effect::Wheel { units: 250..=260, horizontal: true }]));
    }

    #[test]
    fn zoom_tracks_and_desktops() {
        let mut r = Rig::new();
        r.st.section_mut(Section::Right).slide = SlideAction::Zoom;
        slide_right_edge(&mut r, 0.63);
        assert_eq!(r.fx(), vec![Effect::CtrlWheel(2)]);

        let mut r = Rig::new();
        r.st.section_mut(Section::Right).slide = SlideAction::Tracks;
        slide_right_edge(&mut r, 0.80); // discrete: 0.105 per step, travel 0.26 = 2 steps
        assert_eq!(r.fx(), vec![Effect::Tap { vk: keys::MEDIA_NEXT, times: 2 }]);

        let mut r = Rig::new();
        r.st.section_mut(Section::Right).slide = SlideAction::Desktops;
        slide_right_edge(&mut r, 0.80);
        assert_eq!(
            r.fx(),
            vec![Effect::Combo { vk: keys::RIGHT, mods: vec![keys::CTRL, keys::WIN], times: 2 }]
        );
    }

    #[test]
    fn tabs_hold_alt_for_the_whole_slide_then_release() {
        let mut r = Rig::new();
        r.st.section_mut(Section::Right).slide = SlideAction::Tabs;
        slide_right_edge(&mut r, 0.70); // 0.16 travel / 0.105 = 1 step
        assert_eq!(
            r.fx(),
            vec![
                Effect::Hold { vk: keys::ALT, up: false },
                Effect::Combo { vk: keys::TAB, mods: vec![], times: 1 },
            ]
        );
        r.frame(&[(1, 0.99, 0.80)]); // another step: Alt is already down
        assert_eq!(r.fx(), vec![Effect::Combo { vk: keys::TAB, mods: vec![], times: 1 }]);
        r.frame(&[(1, 0.99, 0.50)]); // backwards uses Shift+Tab
        let fx = r.fx();
        assert!(matches!(&fx[0], Effect::Combo { vk: keys::TAB, mods, .. } if mods == &vec![keys::SHIFT]));
        r.lift();
        assert_eq!(r.fx(), vec![Effect::Hold { vk: keys::ALT, up: true }]);
    }

    #[test]
    fn custom_keys_hold_shared_modifiers() {
        let mut r = Rig::new();
        {
            let s = r.st.section_mut(Section::Right);
            s.slide = SlideAction::Custom;
            s.forward = Some("Alt+Tab".into());
            s.back = Some("Alt+Shift+Tab".into());
            s.hold_modifiers = true;
        }
        slide_right_edge(&mut r, 0.70);
        assert_eq!(
            r.fx(),
            vec![
                Effect::Hold { vk: keys::ALT, up: false },
                Effect::Combo { vk: keys::TAB, mods: vec![], times: 1 },
            ]
        );
        r.frame(&[(1, 0.99, 0.50)]);
        let fx = r.fx();
        assert_eq!(fx, vec![Effect::Combo { vk: keys::TAB, mods: vec![keys::SHIFT], times: fx_times(&fx) }]);
        r.lift();
        assert_eq!(r.fx(), vec![Effect::Hold { vk: keys::ALT, up: true }]);
    }

    fn fx_times(fx: &[Effect]) -> u32 {
        match &fx[0] {
            Effect::Combo { times, .. } => *times,
            _ => 0,
        }
    }

    #[test]
    fn custom_keys_without_hold_press_the_full_combo() {
        let mut r = Rig::new();
        {
            let s = r.st.section_mut(Section::Right);
            s.slide = SlideAction::Custom;
            s.forward = Some("Ctrl+PageDown".into());
            s.back = Some("Ctrl+PageUp".into());
        }
        slide_right_edge(&mut r, 0.70);
        assert_eq!(r.fx(), vec![Effect::Combo { vk: 0x22, mods: vec![keys::CTRL], times: 1 }]);
        r.lift();
        assert!(r.fx().iter().all(|e| !matches!(e, Effect::Hold { .. })), "nothing was held");
    }

    #[test]
    fn custom_keys_with_a_missing_shortcut_tell_the_user() {
        let mut r = Rig::new();
        {
            let s = r.st.section_mut(Section::Right);
            s.slide = SlideAction::Custom;
            s.forward = Some("Hyper+Q".into());
        }
        slide_right_edge(&mut r, 0.70);
        assert_eq!(r.fx(), vec![Effect::HudText("Set a shortcut for this direction in Margin".into())]);
    }

    // --- split edges -----------------------------------------------------------------------

    /// Left edge split: volume on the top half, brightness on the bottom half.
    fn split_left(r: &mut Rig) {
        let left = r.st.section_mut(Section::Left);
        left.set_split(true);
        left.half_mut(true).slide = SlideAction::Brightness;
    }

    #[test]
    fn a_split_edge_runs_the_action_of_the_half_the_slide_starts_in() {
        let mut r = Rig::new();
        split_left(&mut r);
        r.frame(&[(1, 0.01, 0.60)]); // top half
        r.frame(&[(1, 0.01, 0.64)]);
        r.frame(&[(1, 0.01, 0.73)]);
        assert_eq!(r.fx(), vec![Effect::Tap { vk: keys::VOLUME_UP, times: 4 }]);
        r.lift();
        r.fx();
        r.frame(&[(1, 0.01, 0.40)]); // bottom half
        r.frame(&[(1, 0.01, 0.44)]);
        assert_eq!(r.fx(), vec![Effect::BrightnessRefresh]);
        r.frame(&[(1, 0.01, 0.62)]); // on into the top half: still brightness
        assert_eq!(r.fx(), vec![Effect::BrightnessNudge(20)]);
    }

    #[test]
    fn a_half_set_to_nothing_stays_normal_touchpad() {
        let mut r = Rig::new();
        split_left(&mut r);
        r.st.section_mut(Section::Left).slide = SlideAction::Off; // top half: nothing
        r.frame(&[(1, 0.01, 0.60)]);
        r.frame(&[(1, 0.01, 0.70)]);
        assert!(!r.engine.freeze_pointer());
        r.lift();
        r.st.activation = Activation::Press;
        assert!(!press(&mut r, (0.05, 0.70)), "a click on the empty half is the app's");
        release(&mut r);
        assert!(press(&mut r, (0.05, 0.30)), "a click on the other half starts it");
        assert_eq!(r.fx(), vec![Effect::BrightnessRefresh]);
        release(&mut r);
    }

    #[test]
    fn each_half_keeps_its_own_custom_keys_and_scroll_options() {
        let mut r = Rig::new();
        {
            let top = r.st.section_mut(Section::Top);
            top.slide = SlideAction::Scroll;
            top.set_split(true);
            top.reverse = true; // left half scrolls the other way
            let right_half = top.half_mut(true);
            right_half.slide = SlideAction::Custom;
            right_half.forward = Some("Ctrl+Y".into());
            right_half.back = Some("Ctrl+Z".into());
        }
        r.frame(&[(1, 0.30, 0.99)]); // left half
        r.frame(&[(1, 0.34, 0.99)]);
        r.frame(&[(1, 0.43, 0.99)]);
        assert!(matches!(r.fx()[..], [Effect::Wheel { units, horizontal: true }] if units < 0), "reversed");
        r.lift();
        r.fx();
        r.frame(&[(1, 0.60, 0.99)]); // right half
        r.frame(&[(1, 0.64, 0.99)]);
        r.frame(&[(1, 0.76, 0.99)]);
        assert_eq!(r.fx(), vec![Effect::Combo { vk: keys::parse_shortcut("Ctrl+Y").unwrap().0, mods: vec![keys::CTRL], times: 1 }]);
    }

    // --- press mode and corners ------------------------------------------------------------

    fn press(r: &mut Rig, at: (f32, f32)) -> bool {
        r.tracker.device_has_button = true;
        r.tracker.commit(&[(1, at.0, at.1)], true);
        r.engine.on_frame(&r.tracker, &r.st, &r.env);
        r.engine.mouse_down(&r.tracker, &r.st, &r.env)
    }

    fn release(r: &mut Rig) {
        r.tracker.commit(&[], false);
        r.engine.mouse_up(&r.st);
        r.engine.on_frame(&r.tracker, &r.st, &r.env);
    }

    #[test]
    fn press_mode_needs_a_real_click_on_an_assigned_edge() {
        let mut r = Rig::new();
        r.st.activation = Activation::Press;
        // no click: nothing starts even when sliding in from the edge
        r.frame(&[(1, 0.01, 0.50)]);
        r.frame(&[(1, 0.01, 0.60)]);
        assert!(!r.engine.freeze_pointer());
        r.lift();

        assert!(press(&mut r, (0.05, 0.50)), "click on the left edge is swallowed");
        assert!(r.engine.freeze_pointer());
        r.tracker.commit(&[(1, 0.05, 0.64)], true);
        r.engine.on_frame(&r.tracker, &r.st, &r.env);
        assert_eq!(r.fx(), vec![Effect::Tap { vk: keys::VOLUME_UP, times: 6 }]); // 0.14 = 3 steps
        release(&mut r);
        assert!(!r.engine.freeze_pointer());
    }

    #[test]
    fn click_in_the_middle_or_without_button_bit_is_not_ours() {
        let mut r = Rig::new();
        r.st.activation = Activation::Press;
        assert!(!press(&mut r, (0.5, 0.5)));
        release(&mut r);
        // tap-to-click: the pad has a button but it is not down
        r.tracker.device_has_button = true;
        r.tracker.commit(&[(1, 0.05, 0.5)], false);
        assert!(!r.engine.mouse_down(&r.tracker, &r.st, &r.env));
    }

    #[test]
    fn each_edge_can_need_a_click_or_not() {
        let mut r = Rig::new(); // slide-in for all
        r.st.section_mut(Section::Left).needs_click = Some(true);
        r.frame(&[(1, 0.01, 0.50)]); // sliding in on the left edge: it needs a click now
        r.frame(&[(1, 0.01, 0.60)]);
        assert!(!r.engine.freeze_pointer());
        r.lift();
        assert!(press(&mut r, (0.05, 0.50)), "a click on the left edge starts it");
        release(&mut r);
        assert!(!press(&mut r, (0.95, 0.50)), "the right edge still works by touch, so its click is the app's");
        release(&mut r);
        slide_right_edge(&mut r, 0.63);
        assert!(r.engine.freeze_pointer());
    }

    fn touch_corner(r: &mut Rig) {
        let s = r.st.section_mut(Section::TopLeft);
        s.needs_click = Some(false);
        s.clicks = vec![ClickSpec { action: ClickAction::Lock, value: None }];
    }

    #[test]
    fn tapping_a_touch_corner_runs_its_action_and_hides_the_taps_click() {
        let mut r = Rig::new();
        touch_corner(&mut r);
        r.frame(&[(1, 0.05, 0.95)]);
        r.env.advance(80);
        r.lift();
        let fx = r.fx();
        assert!(fx.contains(&Effect::RunClick(ClickSpec { action: ClickAction::Lock, value: None })), "{fx:?}");
        // Windows then clicks for the tap: no button bit, so it's swallowed
        r.tracker.device_has_button = true;
        r.env.advance(100);
        assert!(r.engine.mouse_down(&r.tracker, &r.st, &r.env));
        r.engine.mouse_up(&r.st);
        // a later tap-click elsewhere is the app's again
        assert!(!r.engine.mouse_down(&r.tracker, &r.st, &r.env));
    }

    #[test]
    fn a_touch_that_moves_lasts_or_isnt_on_a_touch_corner_is_no_tap() {
        let mut r = Rig::new();
        touch_corner(&mut r);
        r.frame(&[(1, 0.05, 0.95)]);
        r.frame(&[(1, 0.12, 0.90)]); // moved away: pointer use
        r.lift();
        r.frame(&[(2, 0.05, 0.95)]);
        r.env.advance(900); // resting, not tapping
        r.lift();
        r.frame(&[(3, 0.95, 0.95)]); // top-right still needs a click
        r.lift();
        assert!(!r.fx().iter().any(|e| matches!(e, Effect::RunClick(_))));
    }

    #[test]
    fn two_taps_pick_the_second_action_and_a_still_touch_holds() {
        let mut r = Rig::new();
        touch_corner(&mut r);
        let s = r.st.section_mut(Section::TopLeft);
        s.clicks.push(ClickSpec { action: ClickAction::Mute, value: None });
        s.long_press = ClickSpec { action: ClickAction::PlayPause, value: None };
        let mut ran = Vec::new();
        for tap in 0..2 {
            r.frame(&[(1, 0.05, 0.95)]); // touchpads give each new finger the same contact id again
            let fx = r.fx();
            assert_eq!(tap == 1, fx.contains(&Effect::StopClickTimer), "the 2nd touch pauses the wait: {fx:?}");
            r.env.advance(250); // slow taps: well over the 300 ms wait from lift to lift
            r.lift();
            ran.extend(r.fx());
        }
        assert!(ran.contains(&Effect::RunClick(ClickSpec { action: ClickAction::Mute, value: None })), "{ran:?}");

        r.frame(&[(1, 0.05, 0.95)]);
        assert!(r.fx().contains(&Effect::StartHoldTimer));
        r.env.advance(HOLD_MS as u64);
        r.engine.hold_timer_fired(&r.st);
        assert_eq!(r.fx(), vec![Effect::RunClick(ClickSpec { action: ClickAction::PlayPause, value: None })]);
        r.lift();
        assert!(!r.fx().iter().any(|e| matches!(e, Effect::RunClick(_))), "lifting after a hold is no tap");
    }

    #[test]
    fn a_real_press_on_a_touch_corner_counts_once() {
        let mut r = Rig::new();
        touch_corner(&mut r);
        assert!(press(&mut r, (0.05, 0.95)));
        release(&mut r);
        let runs = r.fx().iter().filter(|e| matches!(e, Effect::RunClick(_))).count();
        assert_eq!(runs, 1);
    }

    #[test]
    fn slide_in_mode_leaves_edge_clicks_to_apps() {
        let mut r = Rig::new(); // slide-in
        assert!(!press(&mut r, (0.05, 0.50)));
    }

    #[test]
    fn single_click_corner_runs_immediately() {
        let mut r = Rig::new(); // top-left: show desktop
        assert!(press(&mut r, (0.05, 0.95)));
        release(&mut r);
        let fx = r.fx();
        assert!(fx.contains(&Effect::RunClick(ClickSpec { action: ClickAction::ShowDesktop, value: None })));
    }

    #[test]
    fn corner_waits_for_more_clicks_when_a_longer_combination_exists() {
        let mut r = Rig::new(); // top-right: 1 = task view, 2 = notifications
        assert!(press(&mut r, (0.95, 0.95)));
        release(&mut r);
        let fx = r.fx();
        assert!(fx.contains(&Effect::StartClickTimer));
        assert!(!fx.iter().any(|e| matches!(e, Effect::RunClick(_))), "must wait for a possible second click");

        // timer expires with one click: task view
        r.engine.click_timer_fired(&r.st);
        let fx = r.fx();
        assert!(fx.contains(&Effect::RunClick(ClickSpec { action: ClickAction::TaskView, value: None })));

        // two quick clicks: notifications, no timer needed once the last combination is reached
        assert!(press(&mut r, (0.95, 0.95)));
        release(&mut r);
        r.fx();
        assert!(press(&mut r, (0.95, 0.95)));
        release(&mut r);
        let fx = r.fx();
        assert!(fx.contains(&Effect::RunClick(ClickSpec { action: ClickAction::Notifications, value: None })));
        assert!(!fx.contains(&Effect::StartClickTimer));
    }

    #[test]
    fn triple_click_corner() {
        let mut r = Rig::new(); // bottom-right: play, next, prev
        for _ in 0..3 {
            assert!(press(&mut r, (0.95, 0.05)));
            release(&mut r);
        }
        let runs: Vec<_> = r.fx().into_iter().filter_map(|e| if let Effect::RunClick(c) = e { Some(c.action) } else { None }).collect();
        assert_eq!(runs, vec![ClickAction::PrevTrack]);
    }

    #[test]
    fn clicks_on_a_different_corner_restart_the_count() {
        let mut r = Rig::new();
        assert!(press(&mut r, (0.95, 0.05))); // bottom-right once: waits for a second or third click
        release(&mut r);
        r.fx();
        assert!(press(&mut r, (0.05, 0.05))); // bottom-left (lock): count restarts at 1
        release(&mut r);
        let runs: Vec<_> = r.fx().into_iter().filter_map(|e| if let Effect::RunClick(c) = e { Some(c.action) } else { None }).collect();
        // the bottom-right single click is not lost: it runs first, then the lock
        assert_eq!(runs, vec![ClickAction::PlayPause, ClickAction::Lock]);
    }

    #[test]
    fn switching_corners_twice_runs_each_pending_click_once() {
        let mut r = Rig::new();
        assert!(press(&mut r, (0.95, 0.95))); // top-right once (task view, waits for notifications)
        release(&mut r);
        assert!(press(&mut r, (0.95, 0.05))); // bottom-right once (play, waits)
        release(&mut r);
        r.engine.click_timer_fired(&r.st);
        r.engine.click_timer_fired(&r.st); // a stale second timer must not run anything again
        let runs: Vec<_> = r.fx().into_iter().filter_map(|e| if let Effect::RunClick(c) = e { Some(c.action) } else { None }).collect();
        assert_eq!(runs, vec![ClickAction::TaskView, ClickAction::PlayPause]);
    }

    #[test]
    fn unassigned_corner_and_click_slots_do_nothing() {
        let mut r = Rig::new();
        r.st.section_mut(Section::TopLeft).clicks.clear();
        assert!(!press(&mut r, (0.05, 0.95)));

        let mut r = Rig::new();
        r.st.section_mut(Section::TopLeft).clicks = vec![
            ClickSpec { action: ClickAction::None, value: None },
            ClickSpec { action: ClickAction::Mute, value: None },
        ];
        assert!(press(&mut r, (0.05, 0.95)));
        release(&mut r);
        let fx = r.fx();
        assert!(!fx.iter().any(|e| matches!(e, Effect::RunClick(_))), "single click slot is empty");
    }

    fn runs(fx: Vec<Effect>) -> Vec<ClickAction> {
        fx.into_iter().filter_map(|e| if let Effect::RunClick(c) = e { Some(c.action) } else { None }).collect()
    }

    fn long_press(r: &mut Rig, s: Section, action: ClickAction) {
        r.st.section_mut(s).long_press = ClickSpec { action, value: None };
    }

    #[test]
    fn holding_a_corner_runs_its_long_press_and_the_release_is_not_a_click() {
        let mut r = Rig::new(); // bottom-left: 1 click = lock
        long_press(&mut r, Section::BottomLeft, ClickAction::Mute);
        assert!(press(&mut r, (0.05, 0.05)));
        assert!(r.fx().contains(&Effect::StartHoldTimer));
        r.engine.hold_timer_fired(&r.st);
        assert_eq!(runs(r.fx()), vec![ClickAction::Mute]);
        release(&mut r);
        assert_eq!(runs(r.fx()), vec![], "the release after a hold must not lock");
    }

    #[test]
    fn releasing_before_the_hold_time_is_a_normal_click() {
        let mut r = Rig::new();
        long_press(&mut r, Section::BottomLeft, ClickAction::Mute);
        assert!(press(&mut r, (0.05, 0.05)));
        r.fx();
        release(&mut r);
        let fx = r.fx();
        assert!(fx.contains(&Effect::StopHoldTimer));
        assert_eq!(runs(fx), vec![ClickAction::Lock]);
        r.engine.hold_timer_fired(&r.st); // a timer that fires late does nothing
        assert_eq!(runs(r.fx()), vec![]);
    }

    #[test]
    fn a_corner_with_only_a_long_press_is_captured() {
        let mut r = Rig::new();
        r.st.section_mut(Section::TopLeft).clicks.clear();
        long_press(&mut r, Section::TopLeft, ClickAction::Lock);
        assert!(press(&mut r, (0.05, 0.95)), "the press belongs to Margin");
        release(&mut r);
        assert_eq!(runs(r.fx()), vec![], "a short press runs nothing");
        assert!(press(&mut r, (0.05, 0.95)));
        r.engine.hold_timer_fired(&r.st);
        assert_eq!(runs(r.fx()), vec![ClickAction::Lock]);
    }

    #[test]
    fn a_corner_without_a_long_press_never_starts_the_hold_timer() {
        let mut r = Rig::new();
        assert!(press(&mut r, (0.05, 0.05)));
        assert!(!r.fx().contains(&Effect::StartHoldTimer));
    }

    #[test]
    fn a_hold_runs_another_corners_waiting_clicks_first() {
        let mut r = Rig::new(); // top-right: 1 = task view, waits for a second click
        long_press(&mut r, Section::BottomLeft, ClickAction::Mute);
        assert!(press(&mut r, (0.95, 0.95)));
        release(&mut r);
        r.fx();
        assert!(press(&mut r, (0.05, 0.05)));
        r.engine.hold_timer_fired(&r.st);
        assert_eq!(runs(r.fx()), vec![ClickAction::TaskView, ClickAction::Mute]);
    }

    #[test]
    fn the_second_click_of_a_double_click_does_not_start_a_hold() {
        let mut r = Rig::new(); // top-right: 1 = task view, 2 = notifications
        long_press(&mut r, Section::TopRight, ClickAction::Mute);
        assert!(press(&mut r, (0.95, 0.95)));
        release(&mut r);
        r.fx();
        assert!(press(&mut r, (0.95, 0.95)));
        assert!(!r.fx().contains(&Effect::StartHoldTimer));
        release(&mut r);
        assert_eq!(runs(r.fx()), vec![ClickAction::Notifications]);
    }

    #[test]
    fn idle_only_between_gestures() {
        let mut r = Rig::new();
        assert!(r.engine.is_idle());
        r.frame(&[(1, 0.01, 0.50)]);
        r.frame(&[(1, 0.01, 0.56)]); // slide on the left edge has started
        assert!(!r.engine.is_idle(), "a slide keeps its settings");
        r.lift();
        assert!(r.engine.is_idle());
        assert!(press(&mut r, (0.95, 0.95))); // top-right: waits for a second click
        assert!(!r.engine.is_idle(), "the click is held");
        release(&mut r);
        assert!(!r.engine.is_idle(), "a second click may follow");
        r.engine.click_timer_fired(&r.st);
        assert!(r.engine.is_idle());
    }

    #[test]
    fn a_lost_button_up_is_recovered_on_the_next_click() {
        let mut r = Rig::new();
        assert!(press(&mut r, (0.05, 0.95))); // corner down, never released
        assert!(press(&mut r, (0.05, 0.95)), "next click still works");
    }

    #[test]
    fn reset_stops_a_running_slide_and_releases_held_keys() {
        let mut r = Rig::new();
        r.st.section_mut(Section::Right).slide = SlideAction::Tabs;
        slide_right_edge(&mut r, 0.70);
        r.fx();
        r.engine.reset();
        assert_eq!(r.fx(), vec![Effect::Hold { vk: keys::ALT, up: true }]);
        assert!(!r.engine.freeze_pointer());
    }
}
