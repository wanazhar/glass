use serde_json::{Value, json};
use std::{
    collections::HashSet,
    ffi::{CString, c_char, c_int, c_uint, c_ulong, c_void},
    slice,
    sync::Mutex,
    thread,
    time::Duration,
};

use super::{HEIGHT, InputError, WIDTH};

const DRAG_STEPS: i32 = 12;

pub(super) fn inject(
    display: &str,
    cookie: &[u8; 16],
    action: &str,
    value: &Value,
) -> Result<(), InputError> {
    let click_button = (action == "pointer-click")
        .then(|| {
            button_id(value["button"].as_str().unwrap_or("left"))
                .ok_or(InputError::Invalid("button must be left, middle, or right"))
        })
        .transpose()?;
    let loaded = XTest::load()?;
    let display_name = CString::new(display).map_err(|_| InputError::Invalid("Invalid display"))?;
    let _auth_lock = AUTH_LOCK.lock().map_err(|_| InputError::Unavailable)?;
    let xdisplay = unsafe { loaded.open_authorized_display(display_name.as_ptr(), cookie) };
    if xdisplay.is_null() {
        return Err(InputError::Display(
            "Could not open the managed display".into(),
        ));
    }
    let _close = DisplayGuard {
        display: xdisplay,
        close: loaded.close_display,
    };
    match action {
        "pointer-double-click" | "pointer-triple-click" => {
            let (x, y) = coordinates(value)?;
            let button = button_id(value["button"].as_str().unwrap_or("left"))
                .ok_or(InputError::Invalid("button must be left, middle, or right"))?;
            unsafe {
                (loaded.motion)(xdisplay, 0, x, y, 0);
            }
            let clicks = if action == "pointer-triple-click" {
                3
            } else {
                2
            };
            for _ in 0..clicks {
                unsafe {
                    (loaded.button)(xdisplay, button as c_uint, 1, 0);
                    (loaded.button)(xdisplay, button as c_uint, 0, 0);
                    (loaded.flush)(xdisplay);
                }
                thread::sleep(Duration::from_millis(40));
            }
        }
        "pointer-drag" => {
            let (x, y) = coordinates(value)?;
            let (to_x, to_y) = drag_destination(value)?;
            let step = |delay: u64| {
                unsafe {
                    (loaded.flush)(xdisplay);
                }
                thread::sleep(Duration::from_millis(delay));
            };
            unsafe {
                (loaded.motion)(xdisplay, 0, x, y, 0);
            }
            step(30);
            unsafe {
                (loaded.button)(xdisplay, 1, 1, 0);
            }
            step(60);
            for index in 1..=DRAG_STEPS {
                let px = x + (to_x - x) * index / DRAG_STEPS;
                let py = y + (to_y - y) * index / DRAG_STEPS;
                unsafe {
                    (loaded.motion)(xdisplay, 0, px, py, 0);
                }
                step(16);
            }
            step(60);
            unsafe {
                (loaded.button)(xdisplay, 1, 0, 0);
            }
        }
        "pointer-move" | "pointer-button" | "pointer-click" | "scroll" => {
            let button_event = if action == "pointer-button" {
                Some((
                    button_id(value["button"].as_str().unwrap_or_default())
                        .ok_or(InputError::Invalid("button must be left, middle, or right"))?,
                    value["pressed"]
                        .as_bool()
                        .ok_or(InputError::Invalid("pressed must be a boolean"))?,
                ))
            } else {
                None
            };
            if action != "pointer-button" || value.get("x").is_some() || value.get("y").is_some() {
                let (x, y) = coordinates(value)?;
                unsafe {
                    (loaded.motion)(xdisplay, 0, x, y, 0);
                }
            }
            if let Some((button, pressed)) = button_event {
                unsafe {
                    (loaded.button)(xdisplay, button as c_uint, if pressed { 1 } else { 0 }, 0);
                }
            } else if let Some(button) = click_button {
                unsafe {
                    (loaded.button)(xdisplay, button as c_uint, 1, 0);
                    (loaded.button)(xdisplay, button as c_uint, 0, 0);
                }
            } else if action == "scroll" {
                let dx = bounded_delta(value.get("deltaX").and_then(Value::as_f64).unwrap_or(0.0));
                let dy = bounded_delta(value.get("deltaY").and_then(Value::as_f64).unwrap_or(0.0));
                for _ in 0..dx.unsigned_abs() {
                    unsafe {
                        (loaded.button)(xdisplay, if dx < 0 { 6 } else { 7 }, 1, 0);
                        (loaded.button)(xdisplay, if dx < 0 { 6 } else { 7 }, 0, 0);
                    }
                }
                for _ in 0..dy.unsigned_abs() {
                    unsafe {
                        (loaded.button)(xdisplay, if dy < 0 { 4 } else { 5 }, 1, 0);
                        (loaded.button)(xdisplay, if dy < 0 { 4 } else { 5 }, 0, 0);
                    }
                }
            }
        }
        "key" => {
            let key = value["key"]
                .as_str()
                .ok_or(InputError::Invalid("key must be a string"))?;
            let pressed = value["pressed"]
                .as_bool()
                .ok_or(InputError::Invalid("pressed must be a boolean"))?;
            let key = key_name(key).ok_or(InputError::Invalid(KEY_UNSUPPORTED))?;
            send_key(&loaded, xdisplay, key, pressed)?;
        }
        "key-tap" => {
            let key = value["key"]
                .as_str()
                .ok_or(InputError::Invalid("key must be a string"))?;
            let key = key_name(key).ok_or(InputError::Invalid(KEY_UNSUPPORTED))?;
            tap_key(&loaded, xdisplay, key)?;
        }
        "key-chord" => {
            let keys = value["keys"]
                .as_array()
                .ok_or(InputError::Invalid("keys must be an array"))?;
            let names = validate_key_chord(keys)?;
            let modifiers = &names[..names.len() - 1];
            let target = names[names.len() - 1];
            let mut pressed = Vec::new();
            for modifier in modifiers {
                if let Err(error) = send_key(&loaded, xdisplay, modifier, true) {
                    for held in pressed.into_iter().rev() {
                        let _ = send_key(&loaded, xdisplay, held, false);
                    }
                    return Err(error);
                }
                pressed.push(*modifier);
            }
            let target_result = tap_key(&loaded, xdisplay, target);
            let mut release_error = None;
            for modifier in pressed.into_iter().rev() {
                if let Err(error) = send_key(&loaded, xdisplay, modifier, false) {
                    release_error.get_or_insert(error);
                }
            }
            target_result?;
            if let Some(error) = release_error {
                return Err(error);
            }
        }
        "text" => {
            let text = value["text"]
                .as_str()
                .ok_or(InputError::Invalid("text must be a string"))?;
            validate_text(text)?;
            for character in text.chars() {
                if character == '\n' {
                    send_key(&loaded, xdisplay, "Return", true)?;
                    send_key(&loaded, xdisplay, "Return", false)?;
                    continue;
                }
                if character == '\t' {
                    send_key(&loaded, xdisplay, "Tab", true)?;
                    send_key(&loaded, xdisplay, "Tab", false)?;
                    continue;
                }
                if character.is_ascii() {
                    send_character(&loaded, xdisplay, character)?;
                } else {
                    send_unicode_character(&loaded, xdisplay, character)?;
                }
            }
        }
        _ => {
            return Err(InputError::Invalid(
                "action must be pointer-move, pointer-button, pointer-click, pointer-double-click, pointer-triple-click, pointer-drag, key, key-tap, key-chord, text, or scroll",
            ));
        }
    }
    unsafe {
        (loaded.flush)(xdisplay);
    }
    Ok(())
}

pub(super) fn decode_cookie(hex: &str) -> Result<[u8; 16], String> {
    if hex.len() != 32 {
        return Err("Invalid managed desktop cookie".into());
    }
    let digit = |value: u8| match value {
        b'0'..=b'9' => Some(value - b'0'),
        b'a'..=b'f' => Some(value - b'a' + 10),
        _ => None,
    };
    let mut bytes = [0u8; 16];
    for (index, pair) in hex.as_bytes().as_chunks::<2>().0.iter().enumerate() {
        bytes[index] = digit(pair[0]).ok_or("Invalid managed desktop cookie")? * 16
            + digit(pair[1]).ok_or("Invalid managed desktop cookie")?;
    }
    Ok(bytes)
}

pub(super) fn button_id(button: &str) -> Option<u8> {
    match button {
        "left" => Some(1),
        "middle" => Some(2),
        "right" => Some(3),
        _ => None,
    }
}

pub(super) fn release_held(
    display: &str,
    cookie: &[u8; 16],
    buttons: &HashSet<u8>,
    keys: &HashSet<String>,
) -> Result<(), InputError> {
    if buttons.is_empty() && keys.is_empty() {
        return Ok(());
    }
    let loaded = XTest::load()?;
    let display_name = CString::new(display).map_err(|_| InputError::Invalid("Invalid display"))?;
    let _auth_lock = AUTH_LOCK.lock().map_err(|_| InputError::Unavailable)?;
    let xdisplay = unsafe { loaded.open_authorized_display(display_name.as_ptr(), cookie) };
    if xdisplay.is_null() {
        return Err(InputError::Display(
            "Could not open the managed display".into(),
        ));
    }
    let _close = DisplayGuard {
        display: xdisplay,
        close: loaded.close_display,
    };
    for button in buttons {
        unsafe {
            (loaded.button)(xdisplay, *button as c_uint, 0, 0);
        }
    }
    for key in keys {
        let Some(name) = key_name(key) else { continue };
        send_key(&loaded, xdisplay, name, false)?;
    }
    unsafe {
        (loaded.flush)(xdisplay);
    }
    Ok(())
}

/// Releases any XTest state left in the isolated server if its prior Gateway
/// exited before it could persist/release its local held-key bookkeeping.
pub(super) fn release_all(display: &str, cookie: &[u8; 16]) -> Result<(), InputError> {
    let loaded = XTest::load()?;
    let display_name = CString::new(display).map_err(|_| InputError::Invalid("Invalid display"))?;
    let _auth_lock = AUTH_LOCK.lock().map_err(|_| InputError::Unavailable)?;
    let xdisplay = unsafe { loaded.open_authorized_display(display_name.as_ptr(), cookie) };
    if xdisplay.is_null() {
        return Err(InputError::Display(
            "Could not open the managed display".into(),
        ));
    }
    let _close = DisplayGuard {
        display: xdisplay,
        close: loaded.close_display,
    };

    let mut keymap = [0 as c_char; 32];
    if unsafe { (loaded.query_keymap)(xdisplay, keymap.as_mut_ptr()) } == 0 {
        return Err(InputError::Display(
            "Could not inspect managed display key state".into(),
        ));
    }
    for keycode in 8..=255u16 {
        let byte = keymap[(keycode / 8) as usize];
        if byte & (1 << (keycode % 8)) != 0 {
            unsafe {
                (loaded.key)(xdisplay, keycode as c_uint, 0, 0);
            }
        }
    }

    let root = unsafe { (loaded.default_root_window)(xdisplay) };
    let mut root_return = 0;
    let mut child_return = 0;
    let mut root_x = 0;
    let mut root_y = 0;
    let mut win_x = 0;
    let mut win_y = 0;
    let mut mask = 0;
    if unsafe {
        (loaded.query_pointer)(
            xdisplay,
            root,
            &mut root_return,
            &mut child_return,
            &mut root_x,
            &mut root_y,
            &mut win_x,
            &mut win_y,
            &mut mask,
        )
    } == 0
    {
        return Err(InputError::Display(
            "Could not inspect managed display pointer state".into(),
        ));
    }
    for button in 1..=5u32 {
        let button_mask = 1u32 << (7 + button);
        if mask & button_mask != 0 {
            unsafe {
                (loaded.button)(xdisplay, button, 0, 0);
            }
        }
    }
    unsafe {
        (loaded.flush)(xdisplay);
    }
    Ok(())
}

pub(super) fn coordinates(value: &Value) -> Result<(c_int, c_int), InputError> {
    let x = value
        .get("x")
        .and_then(Value::as_f64)
        .ok_or(InputError::Invalid("x must be a normalized number"))?;
    let y = value
        .get("y")
        .and_then(Value::as_f64)
        .ok_or(InputError::Invalid("y must be a normalized number"))?;
    if !(0.0..=1.0).contains(&x) || !(0.0..=1.0).contains(&y) {
        return Err(InputError::Invalid("x and y must be between 0 and 1"));
    }
    Ok((
        (x * (WIDTH - 1) as f64).round() as c_int,
        (y * (HEIGHT - 1) as f64).round() as c_int,
    ))
}

pub(super) fn drag_destination(value: &Value) -> Result<(c_int, c_int), InputError> {
    coordinates(&json!({"x": value["toX"], "y": value["toY"]})).map_err(|_| {
        InputError::Invalid("pointer-drag needs toX and toY between 0 and 1 for the drop point")
    })
}

pub(super) fn bounded_delta(delta: f64) -> i64 {
    delta.round().clamp(-20.0, 20.0) as i64
}

fn validate_key_chord(keys: &[Value]) -> Result<Vec<&str>, InputError> {
    if !(2..=4).contains(&keys.len()) {
        return Err(InputError::Invalid("key chord must contain 2 to 4 keys"));
    }
    let mut names = Vec::with_capacity(keys.len());
    for (index, key) in keys.iter().enumerate() {
        let key = key
            .as_str()
            .ok_or(InputError::Invalid("chord keys must be strings"))?;
        let name = key_name(key).ok_or(InputError::Invalid(KEY_UNSUPPORTED))?;
        let modifier = matches!(
            name,
            "Control_L"
                | "Control_R"
                | "Alt_L"
                | "Alt_R"
                | "Shift_L"
                | "Shift_R"
                | "Super_L"
                | "Super_R"
        );
        if modifier != (index + 1 < keys.len()) {
            return Err(InputError::Invalid(
                "key chord must list modifiers first and one non-modifier key last",
            ));
        }
        if names.contains(&name) {
            return Err(InputError::Invalid("key chord cannot repeat a key"));
        }
        names.push(name);
    }
    Ok(names)
}

fn tap_key(api: &XTest, display: *mut c_void, key: &str) -> Result<(), InputError> {
    send_key(api, display, key, true)?;
    if let Err(error) = send_key(api, display, key, false) {
        let _ = send_key(api, display, key, false);
        return Err(error);
    }
    Ok(())
}

const KEY_UNSUPPORTED: &str = "key is not supported; use Enter/Return, Escape/Esc, Tab, BackSpace, Delete, Home, End, PageUp, PageDown, ArrowUp, ArrowDown, ArrowLeft, ArrowRight, Shift, Control/Ctrl, Alt/Option, Meta/Command, Space, F1-F12 or a single character";

pub(super) fn key_name(key: &str) -> Option<&str> {
    let compact = key
        .chars()
        .filter(|character| character.is_ascii_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect::<String>();
    Some(match compact.as_str() {
        "enter" | "return" => "Return",
        "escape" | "esc" => "Escape",
        "tab" => "Tab",
        "backspace" => "BackSpace",
        "delete" | "del" => "Delete",
        "home" => "Home",
        "end" => "End",
        "pageup" => "Page_Up",
        "pagedown" => "Page_Down",
        "arrowup" | "up" => "Up",
        "arrowdown" | "down" => "Down",
        "arrowleft" | "left" => "Left",
        "arrowright" | "right" => "Right",
        "shift" | "shiftl" => "Shift_L",
        "shiftr" => "Shift_R",
        "control" | "ctrl" | "controll" => "Control_L",
        "controlr" | "ctrlr" => "Control_R",
        "alt" | "option" | "altl" => "Alt_L",
        "altr" | "optionr" => "Alt_R",
        "meta" | "super" | "cmd" | "command" | "superl" => "Super_L",
        "metar" | "superr" | "cmdr" | "commandr" => "Super_R",
        "space" | "spacebar" => "space",
        "f1" => "F1",
        "f2" => "F2",
        "f3" => "F3",
        "f4" => "F4",
        "f5" => "F5",
        "f6" => "F6",
        "f7" => "F7",
        "f8" => "F8",
        "f9" => "F9",
        "f10" => "F10",
        "f11" => "F11",
        "f12" => "F12",
        _ if key.len() == 1 && key.as_bytes()[0].is_ascii_alphanumeric() => key,
        _ => return None,
    })
}

fn send_character(api: &XTest, display: *mut c_void, character: char) -> Result<(), InputError> {
    let mut shifted = false;
    let name = match character {
        '!' => {
            shifted = true;
            "1"
        }
        '@' => {
            shifted = true;
            "2"
        }
        '#' => {
            shifted = true;
            "3"
        }
        '$' => {
            shifted = true;
            "4"
        }
        '%' => {
            shifted = true;
            "5"
        }
        '^' => {
            shifted = true;
            "6"
        }
        '&' => {
            shifted = true;
            "7"
        }
        '*' => {
            shifted = true;
            "8"
        }
        '(' => {
            shifted = true;
            "9"
        }
        ')' => {
            shifted = true;
            "0"
        }
        '_' => {
            shifted = true;
            "minus"
        }
        '+' => {
            shifted = true;
            "equal"
        }
        '{' => {
            shifted = true;
            "bracketleft"
        }
        '}' => {
            shifted = true;
            "bracketright"
        }
        '|' => {
            shifted = true;
            "backslash"
        }
        ':' => {
            shifted = true;
            "semicolon"
        }
        '"' => {
            shifted = true;
            "apostrophe"
        }
        '<' => {
            shifted = true;
            "comma"
        }
        '>' => {
            shifted = true;
            "period"
        }
        '?' => {
            shifted = true;
            "slash"
        }
        '~' => {
            shifted = true;
            "grave"
        }
        ' ' => "space",
        '-' => "minus",
        '=' => "equal",
        '[' => "bracketleft",
        ']' => "bracketright",
        '\\' => "backslash",
        ';' => "semicolon",
        '\'' => "apostrophe",
        ',' => "comma",
        '.' => "period",
        '/' => "slash",
        '`' => "grave",
        c if c.is_ascii_alphabetic() => {
            shifted = c.is_ascii_uppercase();
            if shifted { "Shift_L" } else { "" }
        }
        c if c.is_ascii_digit() => {
            return send_named_character(api, display, &c.to_string(), false);
        }
        _ => {
            return Err(InputError::Invalid(
                "text contains an unsupported character",
            ));
        }
    };
    let actual = if character.is_ascii_alphabetic() {
        character.to_ascii_lowercase().to_string()
    } else {
        name.to_owned()
    };
    send_named_character(api, display, &actual, shifted)
}

fn send_named_character(
    api: &XTest,
    display: *mut c_void,
    name: &str,
    shifted: bool,
) -> Result<(), InputError> {
    let name = CString::new(name).map_err(|_| InputError::Invalid("Invalid key"))?;
    let keysym = unsafe { (api.string_to_keysym)(name.as_ptr()) };
    let code = unsafe { (api.keysym_to_keycode)(display, keysym) };
    if code == 0 {
        return Err(InputError::Invalid("Key is unavailable on this display"));
    }
    let shift =
        unsafe { (api.keysym_to_keycode)(display, (api.string_to_keysym)(c"Shift_L".as_ptr())) };
    if shifted {
        unsafe {
            (api.key)(display, shift as c_uint, 1, 0);
        }
    }
    unsafe {
        (api.key)(display, code as c_uint, 1, 0);
        (api.key)(display, code as c_uint, 0, 0);
    }
    if shifted {
        unsafe {
            (api.key)(display, shift as c_uint, 0, 0);
        }
    }
    Ok(())
}

fn send_key(
    api: &XTest,
    display: *mut c_void,
    name: &str,
    pressed: bool,
) -> Result<(), InputError> {
    let name = CString::new(name).map_err(|_| InputError::Invalid("Invalid key"))?;
    let keysym = unsafe { (api.string_to_keysym)(name.as_ptr()) };
    let code = unsafe { (api.keysym_to_keycode)(display, keysym) };
    if code == 0 {
        return Err(InputError::Invalid("Key is unavailable on this display"));
    }
    unsafe {
        (api.key)(display, code as c_uint, if pressed { 1 } else { 0 }, 0);
    }
    Ok(())
}

fn unicode_keysym(character: char) -> c_ulong {
    // X11 reserves 0x01000000..0x0110ffff for direct Unicode keysyms.
    (0x0100_0000 as c_ulong) + (character as u32 as c_ulong)
}

/// Type one Unicode scalar through a persistent direct Unicode keysym
/// allocation. Unlike Ctrl+Shift+U compose, this does not depend on GTK,
/// IBus, or the focused application's input-method support. X11 clients
/// translate the keycode when they read the event, so restoring a temporary
/// keymap immediately after `XSync` can erase the character before the focused
/// application processes it. The managed display is private to the desktop
/// session, so spare keycodes stay allocated for that server's lifetime;
/// GTK/XIM compose remains the fallback when the keymap cannot supply one.
fn send_unicode_character(
    api: &XTest,
    display: *mut c_void,
    character: char,
) -> Result<(), InputError> {
    if send_unicode_keysym(api, display, character).is_ok() {
        return Ok(());
    }
    send_unicode_character_compose(api, display, character)
}

fn send_unicode_keysym(
    api: &XTest,
    display: *mut c_void,
    character: char,
) -> Result<(), InputError> {
    let mut min_keycode = 0;
    let mut max_keycode = 0;
    if unsafe { (api.display_keycodes)(display, &mut min_keycode, &mut max_keycode) } == 0
        || min_keycode < 0
        || max_keycode < min_keycode
    {
        return Err(InputError::Display(
            "Could not inspect managed display keycodes".into(),
        ));
    }
    let count = max_keycode - min_keycode + 1;
    let mut keysyms_per_keycode = 0;
    let mapping = unsafe {
        (api.get_keyboard_mapping)(
            display,
            min_keycode as c_uint,
            count,
            &mut keysyms_per_keycode,
        )
    };
    if mapping.is_null() || keysyms_per_keycode <= 0 {
        return Err(InputError::Display(
            "Could not inspect the managed display keymap".into(),
        ));
    }
    let result = (|| {
        let count = count as usize;
        let per_keycode = keysyms_per_keycode as usize;
        let total = count.checked_mul(per_keycode).ok_or(InputError::Display(
            "Managed display keymap is invalid".into(),
        ))?;
        let keymap = unsafe { slice::from_raw_parts(mapping, total) };
        let empty = (0..count).rev().find(|index| {
            keymap[index * per_keycode..(index + 1) * per_keycode]
                .iter()
                .all(|keysym| *keysym == 0)
        });
        let target_keysym = unicode_keysym(character);
        let existing = (0..count).find(|index| {
            keymap[index * per_keycode..(index + 1) * per_keycode].contains(&target_keysym)
        });
        // Xvfb/evdev normally has spare high keycodes. A keysym can also
        // exist only on one shift level, in which case that existing keycode
        // is normalized across every level. Prefer an existing direct mapping:
        // keysym lookup otherwise sees the duplicate it already carried
        // instead of a newly allocated spare keycode. Never overwrite a real
        // key; without a spare mapping the caller falls back to compose.
        let Some(keycode_index) = existing.or(empty) else {
            return Err(InputError::Display(
                "Managed display keymap has no spare keycode for Unicode input".into(),
            ));
        };
        let offset = keycode_index * per_keycode;
        let original = keymap[offset..offset + per_keycode].to_vec();
        // Fill every shift/group level with the same direct Unicode keysym.
        // A modifier already down in the focused application then cannot turn
        // the allocated key into an empty second-level keysym.
        let mut replacement = vec![target_keysym; per_keycode];
        let keycode = min_keycode + keycode_index as i32;
        if !(0..=255).contains(&keycode) {
            return Err(InputError::Display(
                "Managed display keymap is invalid".into(),
            ));
        }
        let changed = original.iter().any(|keysym| *keysym != target_keysym);
        unsafe {
            if changed {
                (api.change_keyboard_mapping)(
                    display,
                    keycode,
                    keysyms_per_keycode,
                    replacement.as_mut_ptr(),
                    1,
                );
            }
            (api.flush)(display);
            (api.sync)(display, 0);
            if (api.keysym_to_keycode)(display, target_keysym) as i32 != keycode {
                if changed {
                    let mut restore = original;
                    (api.change_keyboard_mapping)(
                        display,
                        keycode,
                        keysyms_per_keycode,
                        restore.as_mut_ptr(),
                        1,
                    );
                    (api.flush)(display);
                    (api.sync)(display, 0);
                }
                return Err(InputError::Display(
                    "Could not register a Unicode keysym in the managed display keymap".into(),
                ));
            }
            (api.key)(display, keycode as c_uint, 1, 0);
            (api.key)(display, keycode as c_uint, 0, 0);
            (api.flush)(display);
            (api.sync)(display, 0);
        }
        Ok(())
    })();
    unsafe {
        (api.free)(mapping.cast());
    }
    result
}

/// GTK/XIM Unicode compose fallback for displays whose keymap cannot be
/// inspected. This path depends on input-method support in the focused app.
fn send_unicode_character_compose(
    api: &XTest,
    display: *mut c_void,
    character: char,
) -> Result<(), InputError> {
    send_key(api, display, "Control_L", true)?;
    if let Err(error) = send_key(api, display, "Shift_L", true) {
        let _ = send_key(api, display, "Control_L", false);
        return Err(error);
    }
    let start_compose = send_character(api, display, 'u');
    let release_shift = send_key(api, display, "Shift_L", false);
    let release_control = send_key(api, display, "Control_L", false);
    start_compose?;
    release_shift?;
    release_control?;
    for digit in unicode_hex(character).chars() {
        send_character(api, display, digit)?;
    }
    send_key(api, display, "space", true)?;
    send_key(api, display, "space", false)
}

fn validate_text(text: &str) -> Result<(), InputError> {
    if text.len() > 512
        || text
            .chars()
            .any(|ch| ch.is_control() && !matches!(ch, '\n' | '\t'))
    {
        return Err(InputError::Invalid(
            "text must be at most 512 UTF-8 bytes without control characters except newline and tab",
        ));
    }
    Ok(())
}

fn unicode_hex(character: char) -> String {
    format!("{:x}", character as u32)
}

static AUTH_LOCK: Mutex<()> = Mutex::new(());

struct XTest {
    _x11: *mut c_void,
    _xtst: *mut c_void,
    open_display: unsafe extern "C" fn(*const c_char) -> *mut c_void,
    close_display: unsafe extern "C" fn(*mut c_void) -> c_int,
    flush: unsafe extern "C" fn(*mut c_void) -> c_int,
    sync: unsafe extern "C" fn(*mut c_void, c_int) -> c_int,
    keysym_to_keycode: unsafe extern "C" fn(*mut c_void, c_ulong) -> u8,
    string_to_keysym: unsafe extern "C" fn(*const c_char) -> c_ulong,
    set_authorization: unsafe extern "C" fn(*const c_char, c_int, *const c_char, c_int),
    motion: unsafe extern "C" fn(*mut c_void, c_int, c_int, c_int, c_ulong) -> c_int,
    button: unsafe extern "C" fn(*mut c_void, c_uint, c_int, c_ulong) -> c_int,
    key: unsafe extern "C" fn(*mut c_void, c_uint, c_int, c_ulong) -> c_int,
    query_keymap: unsafe extern "C" fn(*mut c_void, *mut c_char) -> c_int,
    display_keycodes: unsafe extern "C" fn(*mut c_void, *mut c_int, *mut c_int) -> c_int,
    get_keyboard_mapping:
        unsafe extern "C" fn(*mut c_void, c_uint, c_int, *mut c_int) -> *mut c_ulong,
    change_keyboard_mapping:
        unsafe extern "C" fn(*mut c_void, c_int, c_int, *mut c_ulong, c_int) -> c_int,
    free: unsafe extern "C" fn(*mut c_void) -> c_int,
    default_root_window: unsafe extern "C" fn(*mut c_void) -> c_ulong,
    query_pointer: unsafe extern "C" fn(
        *mut c_void,
        c_ulong,
        *mut c_ulong,
        *mut c_ulong,
        *mut c_int,
        *mut c_int,
        *mut c_int,
        *mut c_int,
        *mut c_uint,
    ) -> c_int,
}

impl XTest {
    fn load() -> Result<Self, InputError> {
        unsafe {
            let x11 = libc::dlopen(c"libX11.so.6".as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL);
            let xtst = libc::dlopen(c"libXtst.so.6".as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL);
            if x11.is_null() || xtst.is_null() {
                return Err(InputError::Display(
                    "X11 input support is unavailable".into(),
                ));
            }
            Ok(Self {
                _x11: x11,
                _xtst: xtst,
                open_display: load_symbol(x11, c"XOpenDisplay")?,
                close_display: load_symbol(x11, c"XCloseDisplay")?,
                flush: load_symbol(x11, c"XFlush")?,
                sync: load_symbol(x11, c"XSync")?,
                keysym_to_keycode: load_symbol(x11, c"XKeysymToKeycode")?,
                string_to_keysym: load_symbol(x11, c"XStringToKeysym")?,
                set_authorization: load_symbol(x11, c"XSetAuthorization")?,
                motion: load_symbol(xtst, c"XTestFakeMotionEvent")?,
                button: load_symbol(xtst, c"XTestFakeButtonEvent")?,
                key: load_symbol(xtst, c"XTestFakeKeyEvent")?,
                query_keymap: load_symbol(x11, c"XQueryKeymap")?,
                display_keycodes: load_symbol(x11, c"XDisplayKeycodes")?,
                get_keyboard_mapping: load_symbol(x11, c"XGetKeyboardMapping")?,
                change_keyboard_mapping: load_symbol(x11, c"XChangeKeyboardMapping")?,
                free: load_symbol(x11, c"XFree")?,
                default_root_window: load_symbol(x11, c"XDefaultRootWindow")?,
                query_pointer: load_symbol(x11, c"XQueryPointer")?,
            })
        }
    }

    unsafe fn open_authorized_display(
        &self,
        name: *const c_char,
        cookie: &[u8; 16],
    ) -> *mut c_void {
        let protocol = c"MIT-MAGIC-COOKIE-1";
        unsafe {
            (self.set_authorization)(
                protocol.as_ptr(),
                protocol.to_bytes().len() as c_int,
                cookie.as_ptr().cast(),
                cookie.len() as c_int,
            );
            let display = (self.open_display)(name);
            (self.set_authorization)(
                protocol.as_ptr(),
                protocol.to_bytes().len() as c_int,
                std::ptr::null(),
                0,
            );
            display
        }
    }
}

impl Drop for XTest {
    fn drop(&mut self) {
        unsafe {
            libc::dlclose(self._xtst);
            libc::dlclose(self._x11);
        }
    }
}

unsafe fn load_symbol<T: Copy>(
    library: *mut c_void,
    name: &std::ffi::CStr,
) -> Result<T, InputError> {
    let symbol = unsafe { libc::dlsym(library, name.as_ptr()) };
    if symbol.is_null() {
        return Err(InputError::Display(
            "X11 input function is unavailable".into(),
        ));
    }
    Ok(unsafe { std::mem::transmute_copy(&symbol) })
}

struct DisplayGuard {
    display: *mut c_void,
    close: unsafe extern "C" fn(*mut c_void) -> c_int,
}

impl Drop for DisplayGuard {
    fn drop(&mut self) {
        unsafe {
            (self.close)(self.display);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn function_keys_are_supported_by_managed_input() {
        assert_eq!(key_name("F2"), Some("F2"));
        assert_eq!(key_name("F12"), Some("F12"));
        assert_eq!(key_name("F13"), None);
    }

    #[test]
    fn key_chords_require_supported_modifiers_then_one_key() {
        assert_eq!(
            validate_key_chord(&[json!("Alt"), json!("F2")]).unwrap(),
            vec!["Alt_L", "F2"]
        );
        assert_eq!(
            validate_key_chord(&[json!("Control"), json!("Shift"), json!("S")]).unwrap(),
            vec!["Control_L", "Shift_L", "S"]
        );
        assert!(validate_key_chord(&[]).is_err());
        assert!(validate_key_chord(&[json!("Alt")]).is_err());
        assert!(validate_key_chord(&[json!("F2"), json!("Alt")]).is_err());
        assert!(validate_key_chord(&[json!("Alt"), json!("Alt")]).is_err());
        assert!(validate_key_chord(&[json!("Alt"), json!("Unknown")]).is_err());
    }

    #[test]
    fn pointer_click_accepts_supported_button_and_normalized_coordinates() {
        let value = json!({"button":"left","x":0.5,"y":0.25});
        assert_eq!(button_id(value["button"].as_str().unwrap()), Some(1));
        assert_eq!(coordinates(&value).unwrap(), (640, 200));
    }

    #[test]
    fn pointer_click_rejects_unsupported_button_and_out_of_range_coordinates() {
        assert_eq!(button_id("wheel"), None);
        assert!(coordinates(&json!({"x":1.01,"y":0.5})).is_err());
    }

    #[test]
    fn bounded_text_accepts_utf8_and_newlines() {
        assert!(validate_text("Crème brûlée — 東京\nSecond line").is_ok());
        assert!(validate_text(&"é".repeat(256)).is_ok());
        assert!(validate_text(&"é".repeat(257)).is_err());
        assert!(validate_text("a\0b").is_err());
        assert!(validate_text("a\tb\nc").is_ok());
    }

    #[test]
    fn unicode_compose_uses_unpadded_lowercase_hex_codepoints() {
        assert_eq!(unicode_hex('é'), "e9");
        assert_eq!(unicode_hex('🐢'), "1f422");
    }

    #[test]
    fn direct_unicode_keysyms_cover_bmp_and_astral_scalars() {
        assert_eq!(unicode_keysym('é'), 0x0100_00e9);
        assert_eq!(unicode_keysym('🐢'), 0x0101_f422);
    }

    struct FakeKeymapServer {
        min_keycode: c_int,
        keysyms_per_keycode: c_int,
        keymap: Vec<c_ulong>,
        key_events: Vec<(c_uint, c_int)>,
        mapping_writes: Vec<(c_int, Vec<c_ulong>)>,
        fail_keysym_lookup: bool,
    }

    impl FakeKeymapServer {
        fn new() -> Self {
            let min_keycode = 8;
            let keysyms_per_keycode = 2;
            let mut keymap = vec![0; 5 * keysyms_per_keycode as usize];
            keymap[0] = 0x61;
            keymap[2] = 0x62;
            keymap[4] = 0x63;
            Self {
                min_keycode,
                keysyms_per_keycode: keysyms_per_keycode as c_int,
                keymap,
                key_events: Vec::new(),
                mapping_writes: Vec::new(),
                fail_keysym_lookup: false,
            }
        }

        fn keycode_slice(&self, keycode: c_int) -> &[c_ulong] {
            let per_keycode = self.keysyms_per_keycode as usize;
            let index = (keycode - self.min_keycode) as usize;
            &self.keymap[index * per_keycode..(index + 1) * per_keycode]
        }
    }

    unsafe extern "C" fn fake_display_keycodes(
        display: *mut c_void,
        min_keycode: *mut c_int,
        max_keycode: *mut c_int,
    ) -> c_int {
        let state = unsafe { &*(display as *const FakeKeymapServer) };
        let count = state.keymap.len() / state.keysyms_per_keycode as usize;
        unsafe {
            *min_keycode = state.min_keycode;
            *max_keycode = state.min_keycode + count as c_int - 1;
        }
        1
    }

    unsafe extern "C" fn fake_get_keyboard_mapping(
        display: *mut c_void,
        first_keycode: c_uint,
        count: c_int,
        keysyms_per_keycode: *mut c_int,
    ) -> *mut c_ulong {
        let state = unsafe { &*(display as *const FakeKeymapServer) };
        let per_keycode = state.keysyms_per_keycode as usize;
        let first = first_keycode as c_int - state.min_keycode;
        if first < 0 || count <= 0 || first + count > 5 {
            return std::ptr::null_mut();
        }
        let offset = first as usize * per_keycode;
        let len = count as usize * per_keycode;
        unsafe {
            *keysyms_per_keycode = state.keysyms_per_keycode;
            let mapping = libc::malloc(len * std::mem::size_of::<c_ulong>()) as *mut c_ulong;
            if mapping.is_null() {
                return std::ptr::null_mut();
            }
            std::ptr::copy_nonoverlapping(
                state.keymap[offset..offset + len].as_ptr(),
                mapping,
                len,
            );
            mapping
        }
    }

    unsafe extern "C" fn fake_change_keyboard_mapping(
        display: *mut c_void,
        first_keycode: c_int,
        keysyms_per_keycode: c_int,
        keysyms: *mut c_ulong,
        count: c_int,
    ) -> c_int {
        let state = unsafe { &mut *(display as *mut FakeKeymapServer) };
        if count != 1 || keysyms_per_keycode != state.keysyms_per_keycode {
            return 0;
        }
        let per_keycode = state.keysyms_per_keycode as usize;
        let index = (first_keycode - state.min_keycode) as usize;
        let replacement = unsafe { slice::from_raw_parts(keysyms, per_keycode) }.to_vec();
        state
            .mapping_writes
            .push((first_keycode, replacement.clone()));
        state.keymap[index * per_keycode..(index + 1) * per_keycode].copy_from_slice(&replacement);
        1
    }

    unsafe extern "C" fn fake_keysym_to_keycode(display: *mut c_void, keysym: c_ulong) -> u8 {
        let state = unsafe { &*(display as *const FakeKeymapServer) };
        if state.fail_keysym_lookup {
            return 0;
        }
        let per_keycode = state.keysyms_per_keycode as usize;
        for (index, chunk) in state.keymap.chunks(per_keycode).enumerate() {
            if chunk.contains(&keysym) {
                return (state.min_keycode + index as c_int) as u8;
            }
        }
        0
    }

    unsafe extern "C" fn fake_key(
        display: *mut c_void,
        keycode: c_uint,
        pressed: c_int,
        _delay: c_ulong,
    ) -> c_int {
        let state = unsafe { &mut *(display as *mut FakeKeymapServer) };
        state.key_events.push((keycode, pressed));
        1
    }

    unsafe extern "C" fn fake_free(memory: *mut c_void) -> c_int {
        unsafe { libc::free(memory) };
        1
    }

    unsafe extern "C" fn fake_success_int(_display: *mut c_void) -> c_int {
        1
    }

    unsafe extern "C" fn fake_sync(_display: *mut c_void, _discard: c_int) -> c_int {
        1
    }

    unsafe extern "C" fn fake_open_display(_name: *const c_char) -> *mut c_void {
        std::ptr::null_mut()
    }

    unsafe extern "C" fn fake_string_to_keysym(_name: *const c_char) -> c_ulong {
        0
    }

    unsafe extern "C" fn fake_set_authorization(
        _name: *const c_char,
        _name_length: c_int,
        _data: *const c_char,
        _data_length: c_int,
    ) {
    }

    unsafe extern "C" fn fake_motion(
        _display: *mut c_void,
        _screen: c_int,
        _x: c_int,
        _y: c_int,
        _delay: c_ulong,
    ) -> c_int {
        1
    }

    unsafe extern "C" fn fake_button(
        _display: *mut c_void,
        _button: c_uint,
        _pressed: c_int,
        _delay: c_ulong,
    ) -> c_int {
        1
    }

    unsafe extern "C" fn fake_query_keymap(_display: *mut c_void, _keys: *mut c_char) -> c_int {
        1
    }

    unsafe extern "C" fn fake_default_root_window(_display: *mut c_void) -> c_ulong {
        0
    }

    unsafe extern "C" fn fake_query_pointer(
        _display: *mut c_void,
        _window: c_ulong,
        _root: *mut c_ulong,
        _child: *mut c_ulong,
        _root_x: *mut c_int,
        _root_y: *mut c_int,
        _win_x: *mut c_int,
        _win_y: *mut c_int,
        _mask: *mut c_uint,
    ) -> c_int {
        1
    }

    fn fake_keymap_api() -> std::mem::ManuallyDrop<XTest> {
        std::mem::ManuallyDrop::new(XTest {
            _x11: std::ptr::null_mut(),
            _xtst: std::ptr::null_mut(),
            open_display: fake_open_display,
            close_display: fake_success_int,
            flush: fake_success_int,
            sync: fake_sync,
            keysym_to_keycode: fake_keysym_to_keycode,
            string_to_keysym: fake_string_to_keysym,
            set_authorization: fake_set_authorization,
            motion: fake_motion,
            button: fake_button,
            key: fake_key,
            query_keymap: fake_query_keymap,
            display_keycodes: fake_display_keycodes,
            get_keyboard_mapping: fake_get_keyboard_mapping,
            change_keyboard_mapping: fake_change_keyboard_mapping,
            free: fake_free,
            default_root_window: fake_default_root_window,
            query_pointer: fake_query_pointer,
        })
    }

    #[test]
    fn unicode_keysym_allocation_fills_levels_types_and_keeps_the_keymap() {
        let mut server = FakeKeymapServer::new();
        let display = (&mut server as *mut FakeKeymapServer).cast::<c_void>();
        let api = fake_keymap_api();
        send_unicode_keysym(&api, display, '🐢').unwrap();
        send_unicode_keysym(&api, display, '🐢').unwrap();

        let target = unicode_keysym('🐢');
        assert_eq!(server.key_events, [(12, 1), (12, 0), (12, 1), (12, 0)]);
        assert_eq!(server.mapping_writes.len(), 1);
        assert_eq!(server.mapping_writes[0].0, 12);
        assert!(
            server.mapping_writes[0]
                .1
                .iter()
                .all(|keysym| *keysym == target)
        );
        assert!(
            server
                .keycode_slice(12)
                .iter()
                .all(|keysym| *keysym == target)
        );
    }

    #[test]
    fn unicode_keysym_normalizes_an_existing_direct_mapping_across_shift_levels() {
        let mut server = FakeKeymapServer::new();
        let target = unicode_keysym('é');
        let per_keycode = server.keysyms_per_keycode as usize;
        for keycode in 0..4 {
            server.keymap[keycode * per_keycode] = 1;
        }
        server.keymap[3 * per_keycode] = target;
        let display = (&mut server as *mut FakeKeymapServer).cast::<c_void>();
        let api = fake_keymap_api();
        send_unicode_keysym(&api, display, 'é').unwrap();

        assert_eq!(server.key_events, [(11, 1), (11, 0)]);
        assert_eq!(server.mapping_writes.len(), 1);
        assert_eq!(server.mapping_writes[0].0, 11);
        assert!(
            server.mapping_writes[0]
                .1
                .iter()
                .all(|keysym| *keysym == target)
        );
        assert!(
            server
                .keycode_slice(11)
                .iter()
                .all(|keysym| *keysym == target)
        );
    }

    #[test]
    fn duplicate_unicode_keysyms_use_the_first_mapping_keysym_lookup_will_find() {
        let mut server = FakeKeymapServer::new();
        let target = unicode_keysym('é');
        let per_keycode = server.keysyms_per_keycode as usize;
        server.keymap[per_keycode] = target;
        server.keymap[3 * per_keycode] = target;
        let display = (&mut server as *mut FakeKeymapServer).cast::<c_void>();
        let api = fake_keymap_api();
        send_unicode_keysym(&api, display, 'é').unwrap();

        assert_eq!(server.key_events, [(9, 1), (9, 0)]);
        assert_eq!(server.mapping_writes.len(), 1);
        assert_eq!(server.mapping_writes[0].0, 9);
        assert!(
            server
                .keycode_slice(9)
                .iter()
                .all(|keysym| *keysym == target)
        );
    }

    #[test]
    fn unicode_keysym_never_overwrites_a_real_key_when_no_spare_exists() {
        let mut server = FakeKeymapServer::new();
        server.keymap.fill(1);
        let display = (&mut server as *mut FakeKeymapServer).cast::<c_void>();
        let api = fake_keymap_api();
        assert!(send_unicode_keysym(&api, display, '東').is_err());

        assert!(server.key_events.is_empty());
        assert!(server.mapping_writes.is_empty());
        assert!(server.keymap.iter().all(|keysym| *keysym == 1));
    }

    #[test]
    fn unicode_keysym_verification_failure_restores_before_compose_fallback() {
        let mut server = FakeKeymapServer::new();
        server.fail_keysym_lookup = true;
        let display = (&mut server as *mut FakeKeymapServer).cast::<c_void>();
        let api = fake_keymap_api();
        assert!(send_unicode_keysym(&api, display, '東').is_err());

        assert!(server.key_events.is_empty());
        assert_eq!(server.mapping_writes.len(), 2);
        assert!(server.keycode_slice(12).iter().all(|keysym| *keysym == 0));
    }

    #[test]
    fn release_all_clears_pressed_xtest_keys_and_buttons() {
        if std::env::var_os("GLASS_DESKTOP_RELEASE_ALL_E2E").as_deref()
            != Some(std::ffi::OsStr::new("1"))
        {
            return;
        }
        let root = std::env::temp_dir().join(format!(
            "glass-desktop-release-all-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        let workspace = root.join("workspace");
        let sessions = root.join("sessions");
        std::fs::create_dir_all(&workspace).unwrap();
        let session = match super::super::process::start_session_with_environment(
            &workspace,
            &sessions,
            super::super::process::Environment::Xfce,
            super::super::process::Lifecycle::Disposable,
            None,
        ) {
            Ok(session) => session,
            Err(error) => {
                let _ = std::fs::remove_dir_all(&root);
                panic!("managed XFCE session did not start: {error}");
            }
        };
        inject(
            &session.display,
            &session.auth_cookie,
            "key",
            &json!({"key":"a","pressed":true}),
        )
        .unwrap();
        inject(
            &session.display,
            &session.auth_cookie,
            "pointer-button",
            &json!({"button":"left","pressed":true,"x":0.5,"y":0.5}),
        )
        .unwrap();
        release_all(&session.display, &session.auth_cookie).unwrap();

        let api = XTest::load().unwrap();
        let display_name = CString::new(session.display.as_str()).unwrap();
        let xdisplay =
            unsafe { api.open_authorized_display(display_name.as_ptr(), &session.auth_cookie) };
        assert!(!xdisplay.is_null());
        let close = DisplayGuard {
            display: xdisplay,
            close: api.close_display,
        };
        let keycode =
            unsafe { (api.keysym_to_keycode)(xdisplay, (api.string_to_keysym)(c"a".as_ptr())) };
        let mut keymap = [0 as c_char; 32];
        assert_ne!(
            unsafe { (api.query_keymap)(xdisplay, keymap.as_mut_ptr()) },
            0
        );
        let key_down = keymap[keycode as usize / 8] as u8 & (1 << (keycode % 8)) != 0;

        let root_window = unsafe { (api.default_root_window)(xdisplay) };
        let mut root_return = 0;
        let mut child_return = 0;
        let mut root_x = 0;
        let mut root_y = 0;
        let mut win_x = 0;
        let mut win_y = 0;
        let mut mask = 0;
        assert_ne!(
            unsafe {
                (api.query_pointer)(
                    xdisplay,
                    root_window,
                    &mut root_return,
                    &mut child_return,
                    &mut root_x,
                    &mut root_y,
                    &mut win_x,
                    &mut win_y,
                    &mut mask,
                )
            },
            0
        );
        let button_down = mask & (1 << 8) != 0;
        drop(close);
        drop(session);
        std::fs::remove_dir_all(&root).unwrap();
        assert!(!key_down, "release_all left an XTest key pressed");
        assert!(!button_down, "release_all left an XTest button pressed");
    }
}
