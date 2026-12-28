//! Native gamepad bridge. WebView2's browser Gamepad API is unreliable in embedded
//! hosts, so gilrs reads Windows controllers directly and publishes semantic actions
//! to the big-picture frontend through a Tauri event.
use gilrs::{Axis, Button, EventType, Gilrs};
use serde_json::json;
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter};

fn is_virtual(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.contains("vjoy")
        || lower.contains("gvinput")
        || lower.contains("virtual")
        || lower.contains("synthetic")
}

fn action_for_button(button: Button) -> Option<&'static str> {
    match button {
        Button::South => Some("activate"),
        Button::East => Some("back"),
        Button::West => Some("backup"),
        Button::North => Some("edit"),
        Button::DPadUp => Some("up"),
        Button::DPadDown => Some("down"),
        Button::DPadLeft => Some("left"),
        Button::DPadRight => Some("right"),
        Button::LeftTrigger | Button::LeftTrigger2 => Some("tab-prev"),
        Button::RightTrigger | Button::RightTrigger2 => Some("tab-next"),
        Button::Start => Some("start"),
        Button::Select => Some("select"),
        _ => None,
    }
}

fn emit_action(app: &AppHandle, action: &str, name: &str) {
    let _ = app.emit("gamepadInput", json!({ "action": action, "name": name }));
}

pub fn spawn(app: AppHandle) {
    std::thread::Builder::new()
        .name("gamehub-gamepad".to_owned())
        .spawn(move || {
            let mut gilrs = match Gilrs::new() {
                Ok(gilrs) => gilrs,
                Err(_) => return,
            };
            // Announce already-connected real controllers so the UI can show status.
            let mut had_any = false;
            for (_, gamepad) in gilrs.gamepads() {
                if gamepad.is_connected() && !is_virtual(gamepad.name()) {
                    emit_action(&app, "connected", gamepad.name());
                    had_any = true;
                }
            }
            if !had_any {
                emit_action(&app, "no-gamepad", "");
            }

            let mut last_stick_emit = Instant::now() - Duration::from_secs(1);
            loop {
                // Handle discrete buttons and connect/disconnect events.
                while let Some(event) = gilrs.next_event() {
                    let name = gilrs.gamepad(event.id).name().to_owned();
                    if is_virtual(&name) {
                        continue;
                    }
                    match event.event {
                        EventType::ButtonPressed(button, _) => {
                            if let Some(action) = action_for_button(button) {
                                emit_action(&app, action, &name);
                            }
                        }
                        EventType::Connected => emit_action(&app, "connected", &name),
                        EventType::Disconnected => emit_action(&app, "disconnected", &name),
                        _ => {}
                    }
                }

                // Poll the left stick so holding it also repeats navigation. This is
                // important because a stick emits AxisChanged only when its value moves.
                let now = Instant::now();
                if now.duration_since(last_stick_emit) >= Duration::from_millis(240) {
                    'pads: for (_, gamepad) in gilrs.gamepads() {
                        if !gamepad.is_connected() || is_virtual(gamepad.name()) {
                            continue;
                        }
                        let x = gamepad.value(Axis::LeftStickX);
                        let y = gamepad.value(Axis::LeftStickY);
                        if x.abs().max(y.abs()) < 0.65 {
                            continue;
                        }
                        let action = if x.abs() >= y.abs() {
                            if x > 0.0 {
                                "right"
                            } else {
                                "left"
                            }
                        } else if y > 0.0 {
                            "down"
                        } else {
                            "up"
                        };
                        emit_action(&app, action, gamepad.name());
                        last_stick_emit = now;
                        break 'pads;
                    }
                }
                std::thread::sleep(Duration::from_millis(16));
            }
        })
        .ok();
}
