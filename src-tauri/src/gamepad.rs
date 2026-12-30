//! Native gamepad bridge. WebView2's browser Gamepad API is unreliable in embedded
//! hosts, so gilrs reads Windows controllers directly and publishes semantic actions
//! to the big-picture frontend through a Tauri event.
use gilrs::{Axis, Button, EventType, Gilrs};
use serde_json::json;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter, Manager, WindowEvent};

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
        Button::LeftTrigger => Some("tab-prev"),
        Button::RightTrigger => Some("tab-next"),
        Button::LeftTrigger2 => Some("period-prev"),
        Button::RightTrigger2 => Some("period-next"),
        Button::Start => Some("start"),
        Button::Select => Some("select"),
        _ => None,
    }
}

static CURRENT_PAD: std::sync::Mutex<String> = std::sync::Mutex::new(String::new());

#[tauri::command]
pub fn current_gamepad() -> crate::ApiResponse<String> {
    crate::ApiResponse::success(
        CURRENT_PAD
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone(),
    )
}

fn pad_name(pad: &gilrs::Gamepad<'_>) -> String {
    if pad.vendor_id() == Some(0x054c) {
        format!("PlayStation · {}", pad.os_name())
    } else {
        pad.name().to_owned()
    }
}

fn announce(app: &AppHandle, gilrs: &Gilrs) {
    let name = gilrs
        .gamepads()
        .find(|(_, pad)| pad.is_connected() && !is_virtual(pad.name()))
        .map(|(_, pad)| pad_name(&pad));
    if let Some(name) = name {
        emit_action(app, "connected", &name);
    } else {
        emit_action(app, "no-gamepad", "");
    }
}

fn stick_direction(x: f32, y: f32) -> Option<&'static str> {
    if x.abs().max(y.abs()) < 0.65 {
        return None;
    }
    Some(if x.abs() >= y.abs() {
        if x > 0.0 {
            "right"
        } else {
            "left"
        }
    } else if y > 0.0 {
        "up"
    } else {
        "down"
    })
}

fn emit_action(app: &AppHandle, action: &str, name: &str) {
    *CURRENT_PAD.lock().unwrap_or_else(|e| e.into_inner()) = name.to_owned();
    let _ = app.emit("gamepadInput", json!({ "action": action, "name": name }));
}

pub fn spawn(app: AppHandle) {
    let Some(window) = app.get_webview_window("main") else {
        return;
    };
    let focused = Arc::new(AtomicBool::new(window.is_focused().unwrap_or(false)));
    let window_focus = Arc::clone(&focused);
    window.on_window_event(move |event| {
        if let WindowEvent::Focused(value) = event {
            window_focus.store(*value, Ordering::Release);
        }
    });
    std::thread::Builder::new()
        .name("gamehub-gamepad".to_owned())
        .spawn(move || {
            let mut gilrs = match Gilrs::new() {
                Ok(gilrs) => gilrs,
                Err(_) => return,
            };
            announce(&app, &gilrs);
            let mut held = None;
            let mut armed = false;
            let mut repeat_at = Instant::now();
            loop {
                if !focused.load(Ordering::Acquire) {
                    armed = false;
                }
                while let Some(event) = gilrs.next_event() {
                    let name = pad_name(&gilrs.gamepad(event.id));
                    if is_virtual(&name) {
                        continue;
                    }
                    match event.event {
                        EventType::ButtonPressed(button, _) if armed => {
                            if let Some(action) = action_for_button(button) {
                                emit_action(&app, action, &name);
                                if matches!(action, "left" | "right" | "up" | "down") {
                                    held = Some((event.id, action));
                                    repeat_at = Instant::now() + Duration::from_millis(360);
                                }
                            }
                        }
                        EventType::Connected | EventType::Disconnected => {
                            armed = false;
                            announce(&app, &gilrs);
                        }
                        _ => {}
                    }
                }

                // Repeat directions only. Holding confirm or delete never replays it.
                let now = Instant::now();
                let direction = gilrs.gamepads().find_map(|(id, pad)| {
                    if !pad.is_connected() || is_virtual(pad.name()) {
                        return None;
                    }
                    let action = [
                        Button::DPadLeft,
                        Button::DPadRight,
                        Button::DPadUp,
                        Button::DPadDown,
                    ]
                    .into_iter()
                    .find(|&button| pad.is_pressed(button))
                    .and_then(action_for_button)
                    .or_else(|| {
                        stick_direction(pad.value(Axis::LeftStickX), pad.value(Axis::LeftStickY))
                    })?;
                    Some((id, action))
                });
                if !armed {
                    held = None;
                    armed = focused.load(Ordering::Acquire)
                        && direction.is_none()
                        && gilrs.gamepads().all(|(_, pad)| {
                            !pad.is_connected()
                                || is_virtual(pad.name())
                                || ![
                                    Button::South,
                                    Button::East,
                                    Button::West,
                                    Button::North,
                                    Button::LeftTrigger,
                                    Button::RightTrigger,
                                    Button::LeftTrigger2,
                                    Button::RightTrigger2,
                                    Button::Select,
                                    Button::Start,
                                ]
                                .iter()
                                .any(|button| pad.is_pressed(*button))
                        });
                    std::thread::sleep(Duration::from_millis(16));
                    continue;
                }
                if let Some((id, action)) = direction {
                    if direction != held || now >= repeat_at {
                        emit_action(&app, action, &pad_name(&gilrs.gamepad(id)));
                        repeat_at =
                            now + Duration::from_millis(if direction == held { 155 } else { 360 });
                    }
                }
                held = direction;
                std::thread::sleep(Duration::from_millis(16));
            }
        })
        .ok();
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_shoulders_change_pages() {
        assert_eq!(action_for_button(Button::LeftTrigger), Some("tab-prev"));
        assert_eq!(action_for_button(Button::RightTrigger), Some("tab-next"));
        assert_eq!(action_for_button(Button::LeftTrigger2), Some("period-prev"));
        assert_eq!(action_for_button(Button::RightTrigger2), Some("period-next"));
    }

    #[test]
    fn stick_and_dpad_agree() {
        assert_eq!(stick_direction(0.1, 0.5), None);
        assert_eq!(
            stick_direction(0.5, 0.95),
            action_for_button(Button::DPadUp)
        );
        assert_eq!(
            stick_direction(0.1, -0.8),
            action_for_button(Button::DPadDown)
        );
        assert_eq!(
            stick_direction(-0.8, 0.1),
            action_for_button(Button::DPadLeft)
        );
        assert_eq!(
            stick_direction(0.8, 0.1),
            action_for_button(Button::DPadRight)
        );
    }
}
