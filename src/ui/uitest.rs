//! Yalnızca `uitest` özelliğiyle: standart girdiden gelen komutları arayüz olaylarına çevirir.
use super::Repaint;
use egui::*;
use std::path::PathBuf;
use std::sync::mpsc::{channel, Receiver};
use std::time::Instant;
use winit::event_loop::EventLoopProxy;

/// Basılı tutulan Shift
pub static SHIFT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub enum Step {
    Events(Vec<Event>),
    Shot(PathBuf),
}

pub fn listen(proxy: EventLoopProxy<Repaint>) -> Receiver<Step> {
    let (tx, rx) = channel();
    std::thread::spawn(move || {
        for l in std::io::stdin().lines().map_while(Result::ok) {
            let (k, v) = l.split_once(' ').unwrap_or((&l, ""));
            let n: Vec<f32> = v.split(',').filter_map(|x| x.parse().ok()).collect();
            let at = || pos2(n[0], n[1]);
            let button = |pressed| Event::PointerButton { pos: at(), button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE };
            let s = match k {
                "move" => Step::Events(vec![Event::PointerMoved(at())]),
                "down" => Step::Events(vec![Event::PointerMoved(at()), button(true)]),
                "up" => Step::Events(vec![Event::PointerMoved(at()), button(false)]),
                "mdown" | "mup" => Step::Events(vec![Event::PointerMoved(at()), Event::PointerButton { pos: at(), button: PointerButton::Middle, pressed: k == "mdown", modifiers: Modifiers::NONE }]),
                "rdown" | "rup" => Step::Events(vec![Event::PointerMoved(at()), Event::PointerButton { pos: at(), button: PointerButton::Secondary, pressed: k == "rdown", modifiers: Modifiers::NONE }]),
                "wheel" => Step::Events(vec![Event::MouseWheel { unit: MouseWheelUnit::Line, delta: vec2(0.0, n[0]), modifiers: Modifiers::NONE }]),
                "text" => Step::Events(vec![Event::Text(v.into())]),
                "key" => {
                    let (ctrl, name) = v.strip_prefix("Ctrl+").map_or((false, v), |n| (true, n));
                    let modifiers = if ctrl { Modifiers::COMMAND | Modifiers::CTRL } else { Modifiers::NONE };
                    let key = Key::from_name(name).expect("tuş adı");
                    Step::Events(vec![true, false].into_iter().map(|pressed| Event::Key { key, physical_key: None, pressed, repeat: false, modifiers }).collect())
                }
                "shift" => {
                    SHIFT.store(v == "1", std::sync::atomic::Ordering::Relaxed);
                    Step::Events(vec![])
                }
                "shot" => Step::Shot(v.into()),
                _ => continue,
            };
            let _ = tx.send(s);
            let _ = proxy.send_event(Repaint(Instant::now()));
        }
    });
    rx
}
