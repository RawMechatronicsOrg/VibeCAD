//! The view as a tab of FreeCAD (`vibecad --attach`): this window is never shown. Its frames go
//! to FreeCAD, which draws them in an ordinary Qt widget and sends back that widget's mouse,
//! keys and size. No window of one process is a child of the other's: that would tie the two
//! processes' input together, and a moment's wait in either could freeze both for good.
//!
//! The window stays visible, far off the screen, because eframe paints a hidden window at most
//! ten times a second.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Receiver;
use std::sync::{Arc, Mutex};

use eframe::egui;
use serde_json::Value;

use crate::worker::{Event, Frames};

/// Where the window waits while FreeCAD shows its frames.
pub const OFF_SCREEN: [f32; 2] = [-32000.0, -32000.0];

pub struct Tab {
    frames: Frames,
    /// Worker events read while looking for input, for the app's own loop.
    deferred: VecDeque<Event>,
    focused: bool,
    modifiers: egui::Modifiers,
    /// Passes left that only follow the last screenshot: asking for one makes two more passes
    /// (egui repaints twice for each request), which need no frame of their own unless
    /// something came in or the frame was new.
    follow_ups: u8,
    /// This pass had input or worker events.
    busy_pass: bool,
    sent: Arc<Sent>,
}

/// What the screenshots found, kept by their callbacks.
#[derive(Default)]
struct Sent {
    /// The last frame FreeCAD got: its size and pixels.
    last: Mutex<([usize; 2], Vec<u8>)>,
    /// The last screenshot differed from it. Only then may the pass that follows a screenshot
    /// differ too (an animation); once a screenshot shows nothing new, the passes stop.
    changed: AtomicBool,
}

impl Tab {
    pub fn new(frames: Frames) -> Self {
        Tab {
            frames,
            deferred: VecDeque::new(),
            focused: false,
            modifiers: egui::Modifiers::NONE,
            follow_ups: 0,
            busy_pass: false,
            sent: Arc::default(),
        }
    }

    /// Before a pass: FreeCAD's input into egui's, the rest of the worker's events kept for
    /// `next_event`.
    pub fn pull(&mut self, ctx: &egui::Context, events: &Receiver<Event>, raw: &mut egui::RawInput) {
        while let Ok(ev) = events.try_recv() {
            match ev {
                Event::Input(list) => {
                    for e in list.as_array().into_iter().flatten() {
                        self.input(ctx, e, raw);
                    }
                }
                other => self.deferred.push_back(other),
            }
        }
        raw.focused = self.focused;
        self.busy_pass = !raw.events.is_empty() || !self.deferred.is_empty();
    }

    /// The next worker event that is not input.
    pub fn next_event(&mut self, events: &Receiver<Event>) -> Option<Event> {
        self.deferred.pop_front().or_else(|| events.try_recv().ok())
    }

    /// After a pass: ask for its pixels, unless the pass only follows a screenshot that showed
    /// nothing new, and nothing came in since.
    pub fn after_pass(&mut self, ctx: &egui::Context) {
        if self.follow_ups > 0 && !self.busy_pass && !self.sent.changed.load(Ordering::Relaxed) {
            self.follow_ups -= 1;
            return;
        }
        self.follow_ups = 2;
        let (frames, sent) = (self.frames.clone(), self.sent.clone());
        // egui reads the pixels while it paints this pass, before the next pass begins.
        ctx.request_screenshot(move |image| {
            let [w, h] = image.size;
            let rgba: Vec<u8> = image.pixels.iter().flat_map(|c| c.to_array()).collect();
            let mut last = sent.last.lock().unwrap_or_else(|e| e.into_inner());
            let changed = last.0 != [w, h] || last.1 != rgba;
            sent.changed.store(changed, Ordering::Relaxed);
            if changed && frames.send(w, h, rgba.clone()) {
                *last = ([w, h], rgba);
            }
        });
    }

    fn input(&mut self, ctx: &egui::Context, e: &Value, raw: &mut egui::RawInput) {
        let f = |k: &str| e[k].as_f64().unwrap_or(0.0) as f32;
        let mods = e["mods"].as_u64().unwrap_or(0);
        let modifiers = egui::Modifiers {
            alt: mods & 1 != 0,
            ctrl: mods & 2 != 0,
            shift: mods & 4 != 0,
            mac_cmd: false,
            command: mods & 2 != 0,
        };
        if modifiers != self.modifiers {
            self.modifiers = modifiers;
            raw.events.push(egui::Event::ModifiersChanged(modifiers));
        }
        let pos = egui::pos2(f("x"), f("y"));
        match e["t"].as_str().unwrap_or("") {
            "move" => raw.events.push(egui::Event::PointerMoved(pos)),
            "button" => {
                let button = match e["b"].as_u64() {
                    Some(1) => egui::PointerButton::Secondary,
                    Some(2) => egui::PointerButton::Middle,
                    _ => egui::PointerButton::Primary,
                };
                raw.events.push(egui::Event::PointerMoved(pos));
                raw.events.push(egui::Event::PointerButton { pos, button, pressed: e["down"].as_bool() == Some(true), modifiers });
            }
            "wheel" => {
                // The wheel zooms at the pointer, which the tab may not have seen move yet.
                raw.events.push(egui::Event::PointerMoved(pos));
                raw.events.push(egui::Event::MouseWheel {
                    unit: egui::MouseWheelUnit::Line,
                    delta: egui::vec2(f("dx"), f("dy")),
                    phase: egui::TouchPhase::Move,
                    source: egui::MouseWheelSource::Unknown,
                    modifiers,
                });
            }
            "key" => {
                if let Some(key) = e["key"].as_str().and_then(egui::Key::from_name) {
                    raw.events.push(egui::Event::Key {
                        key,
                        physical_key: None,
                        pressed: e["down"].as_bool() == Some(true),
                        repeat: e["repeat"].as_bool() == Some(true),
                        modifiers,
                    });
                }
            }
            "text" => {
                if let Some(text) = e["s"].as_str().filter(|s| !s.is_empty() && !s.chars().any(char::is_control)) {
                    raw.events.push(egui::Event::Text(text.to_string()));
                }
            }
            "leave" => raw.events.push(egui::Event::PointerGone),
            "focus" => {
                self.focused = e["on"].as_bool() == Some(true);
                raw.events.push(egui::Event::WindowFocused(self.focused));
            }
            "resize" => {
                // The tab's size in pixels and its scale: the window takes that many pixels and
                // egui that scale, so a point here is one of Qt's logical pixels there.
                let scale = f("scale").max(0.25);
                let native = ctx.native_pixels_per_point().unwrap_or(1.0).max(0.25);
                ctx.set_zoom_factor(scale / native);
                let size = egui::vec2(f("w").max(64.0), f("h").max(64.0)) / scale;
                ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(size));
            }
            _ => {}
        }
    }
}
