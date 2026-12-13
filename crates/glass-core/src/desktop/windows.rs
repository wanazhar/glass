//! Window listing, focus and close for the managed X11 session.
//!
//! Listing reads `_NET_CLIENT_LIST` and per-window properties through
//! xprop/xwininfo, and focus/close send EWMH client messages through a
//! minimal libX11 client, so none of it depends on wmctrl; wmctrl is only a
//! fallback when libX11 is unavailable.

use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::{Mutex, OnceLock};

use serde_json::{Value, json};

use super::{Desktop, HEIGHT, Lease, WIDTH, clipboard::wait_bounded};

const WMCTRL_MISSING: &str = "wmctrl is not installed; install it (for example `sudo apt install wmctrl`) to use desktop_windows or labelled screenshots";

#[derive(Debug, PartialEq)]
enum Request<'a> {
    List,
    Focus(&'a str),
    Close(&'a str),
}

fn parse(value: &Value) -> Result<(&str, Request<'_>), String> {
    let object = value
        .as_object()
        .ok_or("desktop_windows arguments must be an object")?;
    if object
        .keys()
        .any(|key| !matches!(key.as_str(), "action" | "sessionId" | "id"))
    {
        return Err("desktop_windows accepts only action, sessionId, and id".into());
    }
    let session_id = value["sessionId"]
        .as_str()
        .ok_or("sessionId is required from desktop_status")?;
    let id = || {
        value["id"]
            .as_str()
            .filter(|id| {
                id.len() > 2
                    && id.len() <= 10
                    && id.starts_with("0x")
                    && id[2..].bytes().all(|b| b.is_ascii_hexdigit())
            })
            .ok_or("id must be a window id such as \"0x01a00007\" from desktop_windows list")
    };
    let request = match value["action"].as_str() {
        Some("list") => Request::List,
        Some("focus") => Request::Focus(id()?),
        Some("close") => Request::Close(id()?),
        _ => return Err("action must be `list`, `focus`, or `close`".into()),
    };
    Ok((session_id, request))
}

/// Parses `wmctrl -l -x -G`: id, desktop, x, y, width, height, class, host,
/// title. Desktop -1 includes ordinary applications pinned to all workspaces.
#[cfg(test)]
fn parse_list(output: &str) -> Vec<Value> {
    let round = |value: f64| (value * 10_000.0).round() / 10_000.0;
    output
        .lines()
        .filter_map(|line| {
            let mut rest = line;
            let mut fields = Vec::with_capacity(8);
            for _ in 0..8 {
                rest = rest.trim_start();
                let end = rest.find(char::is_whitespace)?;
                fields.push(&rest[..end]);
                rest = &rest[end..];
            }
            let number = |index: usize| fields[index].parse::<f64>().ok();
            let (x, y, w, h) = (number(2)?, number(3)?, number(4)?, number(5)?);
            Some(json!({
                "id": fields[0],
                "title": rest.trim(),
                "app": fields[6],
                "x": round((x / WIDTH as f64).clamp(0.0, 1.0)),
                "y": round((y / HEIGHT as f64).clamp(0.0, 1.0)),
                "width": round((w / WIDTH as f64).clamp(0.0, 1.0)),
                "height": round((h / HEIGHT as f64).clamp(0.0, 1.0)),
            }))
        })
        .collect()
}

fn window_number(window: &Value) -> Option<u64> {
    u64::from_str_radix(window["id"].as_str()?.strip_prefix("0x")?, 16).ok()
}

/// Keeps listed windows that are in the stacking order, bottom to top.
fn order_by_stacking(windows: Vec<Value>, order: &[u64]) -> Vec<Value> {
    let mut stacked: Vec<(usize, Value)> = windows
        .into_iter()
        .filter_map(|window| {
            let number = window_number(&window)?;
            Some((order.iter().position(|id| *id == number)?, window))
        })
        .collect();
    stacked.sort_by_key(|(position, _)| *position);
    stacked.into_iter().map(|(_, window)| window).collect()
}

fn stack(display: &str, xauthority: &Path) -> Result<Vec<Value>, String> {
    let mut windows = enumerate_windows(display, xauthority)?;
    let output = x11_command(
        "xprop",
        display,
        xauthority,
        &["-root", "_NET_CURRENT_DESKTOP"],
    )?;
    let desktop = property_numbers(&output, "_NET_CURRENT_DESKTOP")
        .first()
        .copied()
        .ok_or("X11 current desktop is unavailable")?;
    for window in &mut windows {
        let id = window["id"].as_str().ok_or("missing window id")?;
        let properties = x11_command(
            "xprop",
            display,
            xauthority,
            &[
                "-id",
                id,
                "_NET_WM_PID",
                "_NET_WM_DESKTOP",
                "_NET_WM_STATE",
                "_NET_FRAME_EXTENTS",
            ],
        )?;
        let geometry = x11_command_lossy("xwininfo", display, xauthority, &["-id", id])?;
        apply_stack_metadata(window, &properties, &geometry, desktop)?;
    }
    let tree = x11_command_bytes("xwininfo", display, xauthority, &["-root", "-tree"])?;
    let mut windows = include_popup_occluders(windows, &tree, desktop, |id| {
        x11_command_lossy(
            "xwininfo",
            display,
            xauthority,
            &["-id", &format!("0x{id:x}")],
        )
    })?;
    for window in windows
        .iter_mut()
        .filter(|window| window["occluderOnly"] == true)
    {
        let id = window_number(window).ok_or("missing popup window id")?;
        window["pid"] = json!(popup_process_id(id, |id| {
            x11_command(
                "xprop",
                display,
                xauthority,
                &[
                    "-id",
                    &format!("0x{id:x}"),
                    "_NET_WM_PID",
                    "WM_CLIENT_LEADER",
                ],
            )
        })?);
    }
    Ok(windows)
}

fn popup_process_id(
    id: u64,
    mut properties: impl FnMut(u64) -> Result<String, String>,
) -> Result<Option<i64>, String> {
    let output = properties(id)?;
    let pid = |output: &str| {
        property_numbers(output, "_NET_WM_PID")
            .first()
            .copied()
            .filter(|pid| *pid > 0)
    };
    if let Some(pid) = pid(&output) {
        return Ok(Some(pid));
    }
    let leader = window_property_id(&output, "WM_CLIENT_LEADER(WINDOW): window id");
    match leader.filter(|leader| *leader != 0 && *leader != id) {
        Some(leader) => Ok(pid(&properties(leader)?)),
        None => Ok(None),
    }
}

fn root_stacking(tree: &[u8], clients: &[u64]) -> Result<Vec<u64>, String> {
    let tree = String::from_utf8_lossy(tree);
    let mut groups: Vec<(u64, Vec<u64>)> = Vec::new();
    let mut root_indent = None;
    for line in tree.lines() {
        let trimmed = line.trim_start();
        let Some(id) = trimmed
            .split_whitespace()
            .next()
            .and_then(|id| id.strip_prefix("0x"))
            .and_then(|id| u64::from_str_radix(id, 16).ok())
        else {
            continue;
        };
        let indent = line.len() - trimmed.len();
        if indent == *root_indent.get_or_insert(indent) {
            groups.push((id, Vec::new()));
        }
        if clients.contains(&id)
            && let Some((_, group)) = groups.last_mut()
        {
            group.push(id);
        }
    }
    let found = groups
        .iter()
        .flat_map(|(_, group)| group)
        .collect::<Vec<_>>();
    if clients.iter().any(|id| !found.contains(&id)) {
        return Err("X11 client list changed while reading the root window tree".into());
    }
    Ok(groups
        .into_iter()
        .rev()
        .flat_map(|(root, group)| {
            if group.is_empty() {
                vec![root]
            } else {
                group.into_iter().rev().collect()
            }
        })
        .collect())
}

fn include_popup_occluders(
    mut windows: Vec<Value>,
    tree: &[u8],
    desktop: i64,
    mut geometry: impl FnMut(u64) -> Result<String, String>,
) -> Result<Vec<Value>, String> {
    let clients = windows.iter().filter_map(window_number).collect::<Vec<_>>();
    let order = root_stacking(tree, &clients)?;
    for id in order.iter().filter(|id| !clients.contains(id)) {
        let geometry = geometry(*id)?;
        if geometry_field(&geometry, "Override Redirect State:") != Some("yes")
            || geometry_field(&geometry, "Map State:") != Some("IsViewable")
            || geometry_field(&geometry, "Class:") != Some("InputOutput")
        {
            continue;
        }
        let mut popup = json!({"id":format!("0x{id:x}"),"occluderOnly":true});
        apply_stack_metadata(&mut popup, "", &geometry, desktop)?;
        popup["visible"] = json!(true);
        windows.push(popup);
    }
    Ok(order_by_stacking(windows, &order))
}

fn geometry_field<'a>(geometry: &'a str, name: &str) -> Option<&'a str> {
    geometry
        .lines()
        .find_map(|line| line.trim().strip_prefix(name).map(str::trim))
}

fn property_numbers(output: &str, name: &str) -> Vec<i64> {
    output
        .lines()
        .find_map(|line| {
            let (property, values) = line.split_once('=')?;
            (property.split('(').next()?.trim() == name).then(|| {
                values
                    .split(',')
                    .filter_map(|value| value.trim().parse().ok())
                    .collect()
            })
        })
        .unwrap_or_default()
}

fn window_property_id(output: &str, name: &str) -> Option<u64> {
    output.lines().find_map(|line| {
        let (property, value) = line.split_once('#')?;
        if property.trim() != name {
            return None;
        }
        u64::from_str_radix(value.trim().strip_prefix("0x")?, 16).ok()
    })
}

fn active_window_id(output: &str) -> Option<u64> {
    window_property_id(output, "_NET_ACTIVE_WINDOW(WINDOW): window id").filter(|id| *id != 0)
}

fn apply_stack_metadata(
    window: &mut Value,
    properties: &str,
    geometry: &str,
    desktop: i64,
) -> Result<(), String> {
    let field = |name: &str| geometry_field(geometry, name);
    let number = |name: &str| {
        field(name)
            .and_then(|value| value.parse::<i64>().ok())
            .ok_or("X11 window geometry is unavailable")
    };
    let extents = property_numbers(properties, "_NET_FRAME_EXTENTS");
    let extent = |index: usize| extents.get(index).copied().unwrap_or(0).max(0) as f64;
    let (left, right, top, bottom) = (extent(0), extent(1), extent(2), extent(3));
    let (x, y, width, height) = (
        number("Absolute upper-left X:")? as f64,
        number("Absolute upper-left Y:")? as f64,
        number("Width:")? as f64,
        number("Height:")? as f64,
    );
    if width <= 0.0 || height <= 0.0 {
        return Err("X11 window geometry is empty".into());
    }
    window["x"] = json!((x - left) / WIDTH as f64);
    window["y"] = json!((y - top) / HEIGHT as f64);
    window["width"] = json!((width + left + right) / WIDTH as f64);
    window["height"] = json!((height + top + bottom) / HEIGHT as f64);
    window["pid"] = json!(
        property_numbers(properties, "_NET_WM_PID")
            .first()
            .copied()
            .filter(|pid| *pid > 0)
    );
    let workspace = property_numbers(properties, "_NET_WM_DESKTOP")
        .first()
        .copied();
    window["desktop"] = json!(workspace);
    let hidden = properties
        .lines()
        .filter(|line| line.starts_with("_NET_WM_STATE("))
        .any(|line| {
            line.split(|c: char| c.is_whitespace() || c == ',')
                .any(|atom| atom == "_NET_WM_STATE_HIDDEN")
        });
    window["visible"] = json!(
        field("Map State:") == Some("IsViewable")
            && !hidden
            && workspace.is_some_and(|workspace| workspace == desktop
                || workspace == -1
                || workspace == u32::MAX as i64)
    );
    Ok(())
}

/// Minimal libX11 client for EWMH client messages, following the input
/// injection loader. Only what focus/close need: intern atoms, send a client
/// message to the root window, flush.
fn x11_client_lock() -> &'static Mutex<()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
}

type X11ErrorHandler = unsafe extern "C" fn(*mut std::ffi::c_void, *mut std::ffi::c_void) -> i32;

/// Xlib reports asynchronous stale-window races through a process-wide error
/// callback whose default can terminate the desktop service. The synchronous
/// callers already inspect their status returns, so X errors only need to be
/// absorbed rather than treated as process-fatal.
unsafe extern "C" fn ignore_x11_error(
    _display: *mut std::ffi::c_void,
    _event: *mut std::ffi::c_void,
) -> i32 {
    0
}

struct X11Client {
    _x11: *mut std::ffi::c_void,
    open_display: unsafe extern "C" fn(*const std::ffi::c_char) -> *mut std::ffi::c_void,
    close_display: unsafe extern "C" fn(*mut std::ffi::c_void) -> i32,
    flush: unsafe extern "C" fn(*mut std::ffi::c_void) -> i32,
    intern_atom: unsafe extern "C" fn(*mut std::ffi::c_void, *const std::ffi::c_char, i32) -> u64,
    send_event: unsafe extern "C" fn(*mut std::ffi::c_void, u64, i32, i64, *const u64) -> i32,
    get_input_focus: unsafe extern "C" fn(*mut std::ffi::c_void, *mut u64, *mut i32) -> i32,
    query_tree: unsafe extern "C" fn(
        *mut std::ffi::c_void,
        u64,
        *mut u64,
        *mut u64,
        *mut *mut u64,
        *mut u32,
    ) -> i32,
    free: unsafe extern "C" fn(*mut std::ffi::c_void) -> i32,
    set_authorization:
        unsafe extern "C" fn(*const std::ffi::c_char, i32, *const std::ffi::c_char, i32),
    set_error_handler: unsafe extern "C" fn(Option<X11ErrorHandler>) -> Option<X11ErrorHandler>,
    default_root_window: unsafe extern "C" fn(*mut std::ffi::c_void) -> u64,
}

impl X11Client {
    fn load() -> Result<Self, String> {
        use std::ffi::{c_char, c_void};
        unsafe fn symbol<T: Copy>(
            library: *mut c_void,
            name: &std::ffi::CStr,
        ) -> Result<T, String> {
            let found = unsafe { libc::dlsym(library, name.as_ptr()) };
            if found.is_null() {
                return Err(format!("libX11 is missing {name:?}"));
            }
            Ok(unsafe { std::mem::transmute_copy(&found) })
        }
        unsafe {
            let x11 = libc::dlopen(c"libX11.so.6".as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL);
            if x11.is_null() {
                return Err("libX11 is unavailable".into());
            }
            let _ = c_char::default;
            let client = Self {
                _x11: x11,
                open_display: symbol(x11, c"XOpenDisplay")?,
                close_display: symbol(x11, c"XCloseDisplay")?,
                flush: symbol(x11, c"XFlush")?,
                intern_atom: symbol(x11, c"XInternAtom")?,
                send_event: symbol(x11, c"XSendEvent")?,
                get_input_focus: symbol(x11, c"XGetInputFocus")?,
                query_tree: symbol(x11, c"XQueryTree")?,
                free: symbol(x11, c"XFree")?,
                set_authorization: symbol(x11, c"XSetAuthorization")?,
                set_error_handler: symbol(x11, c"XSetErrorHandler")?,
                default_root_window: symbol(x11, c"XDefaultRootWindow")?,
            };
            (client.set_error_handler)(Some(ignore_x11_error));
            Ok(client)
        }
    }

    /// Sends an EWMH client message about `window` to the root window, the
    /// way `_NET_ACTIVE_WINDOW` and `_NET_CLOSE_WINDOW` expect.
    fn client_message(
        &self,
        display_name: &str,
        cookie: &[u8; 16],
        message: &std::ffi::CStr,
        window: u64,
        data: [u64; 5],
    ) -> Result<(), String> {
        use std::ffi::CString;
        let name = CString::new(display_name).map_err(|_| "invalid display name".to_owned())?;
        let protocol = c"MIT-MAGIC-COOKIE-1";
        // XSetAuthorization is process-global Xlib state, so the cookie must
        // stay installed across XOpenDisplay without another request path
        // replacing it in between.
        let _x11_lock = x11_client_lock()
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        unsafe {
            (self.set_authorization)(
                protocol.as_ptr(),
                protocol.to_bytes().len() as i32,
                cookie.as_ptr().cast(),
                cookie.len() as i32,
            );
            let display = (self.open_display)(name.as_ptr());
            (self.set_authorization)(
                protocol.as_ptr(),
                protocol.to_bytes().len() as i32,
                std::ptr::null(),
                0,
            );
            if display.is_null() {
                return Err("could not open the managed display".into());
            }
            struct DisplayGuard(
                *mut std::ffi::c_void,
                unsafe extern "C" fn(*mut std::ffi::c_void) -> i32,
            );
            impl Drop for DisplayGuard {
                fn drop(&mut self) {
                    unsafe {
                        (self.1)(self.0);
                    }
                }
            }
            let _guard = DisplayGuard(display, self.close_display);
            let atom = (self.intern_atom)(display, message.as_ptr(), 0);
            let root = (self.default_root_window)(display);
            if atom == 0 || root == 0 {
                return Err("the window manager does not expose EWMH atoms".into());
            }
            // XClientMessageEvent inside the 192-byte XEvent union, LP64
            // layout: type@0, serial@8, send_event@16, display@24, window@32,
            // message_type@40, format@48, data.l@56.
            let mut event = [0u64; 24];
            event[0] = 33; // ClientMessage
            event[2] = 1; // send_event (low 32 bits)
            event[3] = display as u64;
            event[4] = window;
            event[5] = atom;
            event[6] = 32; // format (low 32 bits)
            for (index, value) in data.iter().enumerate() {
                event[7 + index] = *value;
            }
            const SUBSTRUCTURE_NOTIFY_REDIRECT: i64 = (1 << 19) | (1 << 20);
            (self.send_event)(
                display,
                root,
                0,
                SUBSTRUCTURE_NOTIFY_REDIRECT,
                event.as_ptr(),
            );
            (self.flush)(display);
        }
        Ok(())
    }
}

/// Parses the MIT-MAGIC-COOKIE-1 entry for `display_number` out of an
/// Xauthority file: big-endian u16 length-prefixed fields for family,
/// address, display number, auth name and auth data.
fn xauthority_cookie(path: &Path, display: &str) -> Option<[u8; 16]> {
    let bytes = std::fs::read(path).ok()?;
    let number = display
        .rsplit([':', '.'])
        .nth(if display.contains('.') { 1 } else { 0 })
        .or_else(|| display.rsplit(':').next())
        .unwrap_or_default();
    let number = number
        .trim_start_matches(':')
        .split('.')
        .next()
        .unwrap_or(number);
    let mut cursor = 0usize;
    let field = |cursor: &mut usize| -> Option<Vec<u8>> {
        let length = u16::from_be_bytes([*bytes.get(*cursor)?, *bytes.get(*cursor + 1)?]) as usize;
        *cursor += 2;
        let value = bytes.get(*cursor..*cursor + length)?.to_vec();
        *cursor += length;
        Some(value)
    };
    while cursor + 2 <= bytes.len() {
        let mut here = cursor;
        // The address family is a fixed-width two-byte field, unlike the
        // length-prefixed members that follow it.
        let _family = bytes.get(here..here + 2)?;
        here += 2;
        let _address = field(&mut here)?;
        let display_field = field(&mut here)?;
        let name = field(&mut here)?;
        let data = field(&mut here)?;
        if name == b"MIT-MAGIC-COOKIE-1"
            && data.len() == 16
            && String::from_utf8_lossy(&display_field) == number
        {
            return data.try_into().ok();
        }
        cursor = here;
    }
    None
}

/// The X input focus followed up its parent chain. `_NET_ACTIVE_WINDOW` is
/// a window-manager hint and can be absent or point at the wrong owner for a
/// modal system dialog, while this lineage is what XTest keyboard input will
/// actually reach.
fn x11_input_focus_lineage(
    display_name: &str,
    xauthority: &Path,
    candidates: &[u64],
) -> Option<Vec<u64>> {
    use std::ffi::CString;
    let client = X11Client::load().ok()?;
    let cookie = xauthority_cookie(xauthority, display_name)?;
    let name = CString::new(display_name).ok()?;
    let protocol = c"MIT-MAGIC-COOKIE-1";
    // See client_message: authorization selection is process-global Xlib
    // state and must cover the open call atomically within this process.
    let _x11_lock = x11_client_lock()
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    unsafe {
        (client.set_authorization)(
            protocol.as_ptr(),
            protocol.to_bytes().len() as i32,
            cookie.as_ptr().cast(),
            cookie.len() as i32,
        );
        let display = (client.open_display)(name.as_ptr());
        (client.set_authorization)(
            protocol.as_ptr(),
            protocol.to_bytes().len() as i32,
            std::ptr::null(),
            0,
        );
        if display.is_null() {
            return None;
        }
        struct DisplayGuard(
            *mut std::ffi::c_void,
            unsafe extern "C" fn(*mut std::ffi::c_void) -> i32,
        );
        impl Drop for DisplayGuard {
            fn drop(&mut self) {
                unsafe {
                    (self.1)(self.0);
                }
            }
        }
        let _guard = DisplayGuard(display, client.close_display);
        let mut focus = 0u64;
        let mut revert_to = 0i32;
        if (client.get_input_focus)(display, &mut focus, &mut revert_to) == 0 {
            return None;
        }
        if focus <= 1 {
            return Some(Vec::new());
        }
        let query_parent = |window: u64| -> Option<(u64, u64)> {
            let mut root = 0u64;
            let mut parent = 0u64;
            let mut children = std::ptr::null_mut();
            let mut child_count = 0u32;
            let status = (client.query_tree)(
                display,
                window,
                &mut root,
                &mut parent,
                &mut children,
                &mut child_count,
            );
            if !children.is_null() {
                (client.free)(children.cast());
            }
            (status != 0).then_some((parent, root))
        };
        let mut lineage = vec![focus];
        let mut current = focus;
        for _ in 0..32 {
            let Some((parent, root)) = query_parent(current) else {
                break;
            };
            if parent == 0 || parent == current || parent == root {
                break;
            }
            lineage.push(parent);
            current = parent;
        }
        // Window managers often move input focus to a reparenting frame
        // rather than to the client window itself. In that layout the client
        // is a descendant of the focused frame, not an ancestor of it, so
        // walk each candidate's parent chain in the opposite direction as
        // well. This keeps ordinary managed windows attributed while still
        // allowing an otherwise unlisted focused modal to win below.
        if !candidates
            .iter()
            .any(|candidate| lineage.contains(candidate))
        {
            'candidates: for candidate in candidates {
                let mut current = *candidate;
                for _ in 0..32 {
                    let Some((parent, root)) = query_parent(current) else {
                        break;
                    };
                    if lineage.contains(&parent) {
                        return Some(vec![*candidate]);
                    }
                    if parent == 0 || parent == current || parent == root {
                        continue 'candidates;
                    }
                    current = parent;
                }
            }
        }
        Some(lineage)
    }
}

fn focus_or_close(display: &str, xauthority: &Path, id: &str, close: bool) -> Result<(), String> {
    let window = u64::from_str_radix(id.trim_start_matches("0x"), 16)
        .map_err(|_| "invalid window id".to_owned())?;
    let attempt = (|| {
        let client = X11Client::load()?;
        let cookie = xauthority_cookie(xauthority, display)
            .ok_or("no MIT-MAGIC-COOKIE-1 entry for the managed display".to_owned())?;
        let (atom, data) = if close {
            (c"_NET_CLOSE_WINDOW", [0u64, 2, 0, 0, 0])
        } else {
            (c"_NET_ACTIVE_WINDOW", [2u64, 0, 0, 0, 0])
        };
        client.client_message(display, &cookie, atom, window, data)
    })();
    match attempt {
        Ok(()) => Ok(()),
        Err(error) => {
            // wmctrl remains as a fallback where it is installed, but nothing
            // depends on it anymore.
            let flag = if close { "-c" } else { "-a" };
            wmctrl(display, xauthority, &["-i", flag, id])
                .map(|_| ())
                .map_err(|fallback| format!("{error}; wmctrl fallback: {fallback}"))
        }
    }
}

/// Windows from `_NET_CLIENT_LIST` with class and title, no wmctrl. Geometry
/// is filled in later from xwininfo by the stacking metadata.
fn enumerate_windows(display: &str, xauthority: &Path) -> Result<Vec<Value>, String> {
    let stacking = x11_command(
        "xprop",
        display,
        xauthority,
        &["-root", "_NET_CLIENT_LIST_STACKING"],
    )?;
    let output = if stacking.contains('#') {
        stacking
    } else {
        x11_command("xprop", display, xauthority, &["-root", "_NET_CLIENT_LIST"])?
    };
    let ids: Vec<String> = output
        .split('#')
        .nth(1)
        .unwrap_or_default()
        .split(',')
        .map(|id| id.trim().to_owned())
        .filter(|id| id.starts_with("0x"))
        .collect();
    let mut windows = Vec::new();
    for id in ids {
        let properties = x11_command(
            "xprop",
            display,
            xauthority,
            &["-id", &id, "WM_CLASS", "_NET_WM_NAME", "WM_NAME"],
        )
        .unwrap_or_default();
        let mut app = String::new();
        let mut title = String::new();
        for line in properties.lines() {
            if let Some((_, value)) = line.split_once(" = ") {
                let value = value.trim().trim_matches('"');
                if line.starts_with("WM_CLASS") {
                    let quoted: Vec<&str> = line.split('"').collect();
                    let instance = quoted.get(1).copied().unwrap_or_default();
                    let class = quoted.get(3).copied().unwrap_or(instance);
                    app = if instance.is_empty() {
                        class.to_owned()
                    } else {
                        format!("{instance}.{class}")
                    };
                } else if title.is_empty() && !value.is_empty() {
                    title = value.chars().take(200).collect();
                }
            }
        }
        windows.push(
            json!({"id": id, "title": title, "app": app, "x": 0, "y": 0, "width": 0, "height": 0}),
        );
    }
    Ok(windows)
}

fn wmctrl(display: &str, xauthority: &Path, args: &[&str]) -> Result<String, String> {
    let program = std::env::var("GLASS_WMCTRL").unwrap_or_else(|_| "wmctrl".to_owned());
    x11_command(&program, display, xauthority, args)
}

fn x11_command(
    program: &str,
    display: &str,
    xauthority: &Path,
    args: &[&str],
) -> Result<String, String> {
    String::from_utf8(x11_command_bytes(program, display, xauthority, args)?)
        .map_err(|error| error.to_string())
}

fn x11_command_bytes(
    program: &str,
    display: &str,
    xauthority: &Path,
    args: &[&str],
) -> Result<Vec<u8>, String> {
    let mut child = Command::new(program)
        .args(args)
        .env("DISPLAY", display)
        .env("XAUTHORITY", xauthority)
        .env_remove("WAYLAND_DISPLAY")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| {
            if error.kind() == std::io::ErrorKind::NotFound
                && program == std::env::var("GLASS_WMCTRL").unwrap_or_else(|_| "wmctrl".to_owned())
            {
                WMCTRL_MISSING.to_owned()
            } else {
                format!("Could not run {program}: {error}")
            }
        })?;
    let mut pipe = child
        .stdout
        .take()
        .ok_or("X11 command produced no output")?;
    let reader = std::thread::spawn(move || {
        let mut stdout = Vec::new();
        std::io::Read::read_to_end(&mut pipe, &mut stdout).map(|_| stdout)
    });
    let status = wait_bounded(&mut child)?;
    let stdout = reader
        .join()
        .map_err(|_| "X11 command reader stopped")?
        .map_err(|error| error.to_string())?;
    if status.success() {
        Ok(stdout)
    } else {
        Err(
            "The desktop window manager did not answer; call desktop_screenshot to see the desktop"
                .into(),
        )
    }
}

fn x11_command_lossy(
    program: &str,
    display: &str,
    xauthority: &Path,
    args: &[&str],
) -> Result<String, String> {
    Ok(
        String::from_utf8_lossy(&x11_command_bytes(program, display, xauthority, args)?)
            .into_owned(),
    )
}

fn application_windows(
    windows: Vec<Value>,
    mut properties: impl FnMut(&str) -> Result<String, String>,
) -> Result<Vec<Value>, String> {
    let mut applications = Vec::new();
    for window in windows {
        let types = properties(window["id"].as_str().ok_or("missing window id")?)?;
        if !types
            .split(|c: char| c.is_whitespace() || matches!(c, ',' | '='))
            .any(|atom| {
                matches!(
                    atom,
                    "_NET_WM_WINDOW_TYPE_DOCK" | "_NET_WM_WINDOW_TYPE_DESKTOP"
                )
            })
        {
            applications.push(window);
        }
    }
    Ok(applications)
}

pub(super) fn focus_window(display: &str, xauthority: &Path, window: u64) -> Result<(), String> {
    focus_or_close(display, xauthority, &format!("0x{window:x}"), false)
}

pub(super) fn window_list(display: &str, xauthority: &Path) -> Option<Vec<Value>> {
    let mut windows = application_windows(enumerate_windows(display, xauthority).ok()?, |id| {
        x11_command(
            "xprop",
            display,
            xauthority,
            &["-id", id, "_NET_WM_WINDOW_TYPE"],
        )
    })
    .ok()?;
    fill_geometry(display, xauthority, &mut windows);
    Some(windows)
}

fn unmanaged_focus_snapshot(display: &str, xauthority: &Path, id: u64) -> Option<Value> {
    let hex = format!("0x{id:x}");
    let properties = x11_command(
        "xprop",
        display,
        xauthority,
        &[
            "-id",
            &hex,
            "WM_CLASS",
            "_NET_WM_NAME",
            "WM_NAME",
            "_NET_WM_WINDOW_TYPE",
        ],
    )
    .ok()?;
    if properties
        .split(|c: char| c.is_whitespace() || matches!(c, ',' | '='))
        .any(|atom| {
            matches!(
                atom,
                "_NET_WM_WINDOW_TYPE_DOCK" | "_NET_WM_WINDOW_TYPE_DESKTOP"
            )
        })
    {
        return None;
    }
    let mut app = String::new();
    let mut title = String::new();
    for line in properties.lines() {
        let Some((_, value)) = line.split_once(" = ") else {
            continue;
        };
        let value = value.trim().trim_matches('"');
        if line.starts_with("WM_CLASS") {
            let quoted: Vec<&str> = line.split('"').collect();
            let instance = quoted.get(1).copied().unwrap_or_default();
            let class = quoted.get(3).copied().unwrap_or(instance);
            app = if instance.is_empty() {
                class.to_owned()
            } else {
                format!("{instance}.{class}")
            };
        } else if (line.starts_with("_NET_WM_NAME") || line.starts_with("WM_NAME"))
            && title.is_empty()
            && !value.is_empty()
        {
            title = value.chars().take(200).collect();
        }
    }
    // Anonymous child controls are only implementation details of their
    // top-level window. A standalone focused dialog, by contrast, carries a
    // class or title even when the window manager omitted it from the client
    // list or failed to update `_NET_ACTIVE_WINDOW`.
    if app.is_empty() && title.is_empty() {
        return None;
    }
    let mut window = json!({"id":hex,"title":title,"app":app,"x":0,"y":0,"width":0,"height":0});
    fill_geometry(display, xauthority, std::slice::from_mut(&mut window));
    Some(window)
}

enum InputFocus {
    Window(Value),
    None,
    Unavailable,
}

fn input_focus(display: &str, xauthority: &Path, windows: &[Value]) -> InputFocus {
    let candidates: Vec<u64> = windows.iter().filter_map(window_number).collect();
    let Some(lineage) = x11_input_focus_lineage(display, xauthority, &candidates) else {
        return InputFocus::Unavailable;
    };
    if lineage.is_empty() {
        return InputFocus::None;
    }
    for focused in &lineage {
        if let Some(window) = windows
            .iter()
            .find(|window| window_number(window) == Some(*focused))
        {
            return InputFocus::Window(window.clone());
        }
    }
    lineage
        .iter()
        .find_map(|focused| unmanaged_focus_snapshot(display, xauthority, *focused))
        .map(InputFocus::Window)
        .unwrap_or(InputFocus::None)
}

/// The window the X server currently reports active, with the same app,
/// title and geometry fields as a window-list row. Modal system dialogs do
/// not always update `_NET_ACTIVE_WINDOW` even when the user has clicked them
/// and X owns their keyboard focus, so the X input-focus lineage is
/// authoritative whenever it can be read.
pub(super) fn focused_window(display: &str, xauthority: &Path) -> Option<Value> {
    let mut windows = application_windows(enumerate_windows(display, xauthority).ok()?, |id| {
        x11_command(
            "xprop",
            display,
            xauthority,
            &["-id", id, "_NET_WM_WINDOW_TYPE"],
        )
    })
    .ok()?;
    fill_geometry(display, xauthority, &mut windows);
    // XTest input follows the server's input focus, not the window manager's
    // active-window hint. Prefer the real focus whenever it can be attributed;
    // a clicked modal can own it while `_NET_ACTIVE_WINDOW` still names the
    // owner browser window or no window at all.
    match input_focus(display, xauthority, &windows) {
        InputFocus::Window(window) => return Some(window),
        InputFocus::None => return None,
        InputFocus::Unavailable => {}
    }
    let focused = x11_command(
        "xprop",
        display,
        xauthority,
        &["-root", "_NET_ACTIVE_WINDOW"],
    )
    .ok()
    .and_then(|output| active_window_id(&output));
    focused.and_then(|focused| {
        windows
            .iter()
            .find(|window| window_number(window) == Some(focused))
            .cloned()
    })
}

impl Desktop {
    /// Windows bottom to top, for labelled screenshots to skip covered controls.
    pub(super) fn window_stack(&self, session_id: &str) -> Result<Value, String> {
        let (display, xauthority) = {
            let guard = self
                .session
                .lock()
                .map_err(|_| "Desktop state unavailable")?;
            let session = guard
                .as_ref()
                .filter(|session| session.id == session_id)
                .ok_or("The managed desktop session changed; call desktop_status again")?;
            (
                session.display.clone(),
                session.directory.join("Xauthority"),
            )
        };
        Ok(json!({"windows": stack(&display, &xauthority)?}))
    }

    pub(super) fn windows(&self, value: &Value) -> Result<Value, String> {
        self.windows_with(value, run)
    }

    fn windows_with(
        &self,
        value: &Value,
        operation: impl FnOnce(&str, &Path, &str, Request<'_>) -> Result<Value, String>,
    ) -> Result<Value, String> {
        let (session_id, request) = parse(value)?;
        let mut guard = self
            .session
            .lock()
            .map_err(|_| "Desktop state unavailable")?;
        let session = guard
            .as_mut()
            .ok_or("No managed desktop session is running")?;
        if session.id != session_id {
            return Err(
                "The managed desktop session changed; call desktop_status and observe again".into(),
            );
        }
        if request != Request::List && session.lease != Lease::Agent {
            return Err("Desktop input lease is held by the other participant".into());
        }
        let changes_windows = request != Request::List;
        operation(
            &session.display,
            &session.directory.join("Xauthority"),
            session_id,
            request,
        )
        .inspect(|_| {
            if changes_windows {
                session.accessibility_revision = session.accessibility_revision.saturating_add(1);
                session.accessibility_targets.clear();
            }
        })
    }
}

/// Fill each window's geometry from xwininfo, the way the stacking metadata
/// does for focus/occlusion. Without this the list reports zeroed geometry,
/// which makes coordinate targets computed from it land at the origin.
fn fill_geometry(display: &str, xauthority: &Path, windows: &mut [Value]) {
    let desktop = x11_command(
        "xprop",
        display,
        xauthority,
        &["-root", "_NET_CURRENT_DESKTOP"],
    )
    .ok()
    .and_then(|output| {
        property_numbers(&output, "_NET_CURRENT_DESKTOP")
            .first()
            .copied()
    })
    .unwrap_or(0);
    for window in windows.iter_mut() {
        let Some(id) = window["id"].as_str().map(str::to_owned) else {
            continue;
        };
        let properties = x11_command(
            "xprop",
            display,
            xauthority,
            &[
                "-id",
                &id,
                "_NET_WM_PID",
                "_NET_WM_DESKTOP",
                "_NET_WM_STATE",
                "_NET_FRAME_EXTENTS",
            ],
        )
        .unwrap_or_default();
        let Ok(geometry) = x11_command_lossy("xwininfo", display, xauthority, &["-id", &id]) else {
            continue;
        };
        let _ = apply_stack_metadata(window, &properties, &geometry, desktop);
    }
}

fn run(
    display: &str,
    xauthority: &Path,
    session_id: &str,
    request: Request<'_>,
) -> Result<Value, String> {
    let mut windows = application_windows(enumerate_windows(display, xauthority)?, |id| {
        x11_command(
            "xprop",
            display,
            xauthority,
            &["-id", id, "_NET_WM_WINDOW_TYPE"],
        )
    })?;
    fill_geometry(display, xauthority, &mut windows);
    // A successful input-focus query is authoritative even when it says the
    // root/no window owns keyboard focus; only an unavailable query leaves
    // `_NET_ACTIVE_WINDOW` as the best source.
    let focused = match input_focus(display, xauthority, &windows) {
        InputFocus::Window(window) => window_number(&window),
        InputFocus::None => None,
        InputFocus::Unavailable => x11_command(
            "xprop",
            display,
            xauthority,
            &["-root", "_NET_ACTIVE_WINDOW"],
        )
        .ok()
        .and_then(|output| active_window_id(&output))
        .filter(|active| {
            windows
                .iter()
                .any(|window| window_number(window) == Some(*active))
        }),
    };
    for window in &mut windows {
        let is_focused = focused.is_some_and(|id| window_number(window) == Some(id));
        window["focused"] = json!(is_focused);
    }
    let (flag, id, done) = match request {
        Request::List => return Ok(json!({"sessionId": session_id, "windows": windows})),
        Request::Focus(id) => ("-a", id, "focused"),
        Request::Close(id) => ("-c", id, "closed"),
    };
    let same = |other: &str| {
        u64::from_str_radix(&other[2..], 16).ok() == u64::from_str_radix(&id[2..], 16).ok()
    };
    if !windows
        .iter()
        .any(|window| window["id"].as_str().is_some_and(same))
    {
        return Err(format!(
            "no window has id {id}; call desktop_windows with action list for current ids"
        ));
    }
    let _ = flag;
    focus_or_close(
        display,
        xauthority,
        id,
        matches!(request, Request::Close(_)),
    )?;
    Ok(json!({"sessionId": session_id, "id": id, done: true}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn active_window_hex_id_matches_zero_padded_list_id() {
        let active = active_window_id("_NET_ACTIVE_WINDOW(WINDOW): window id # 0x1a00007\n");
        let listed = json!({"id":"0x01a00007"});
        assert_eq!(active, window_number(&listed));
        assert_eq!(
            active_window_id("_NET_ACTIVE_WINDOW(WINDOW): window id # 0x0\n"),
            None
        );
    }

    #[test]
    fn window_operations_hold_the_lease_and_only_mutations_invalidate_targets() {
        let desktop = super::super::tests::desktop_with_test_session(&std::env::temp_dir(), "s");
        let list = json!({"action":"list","sessionId":"s"});
        desktop
            .windows_with(&list, |_, _, _, _| {
                assert!(desktop.session.try_lock().is_err());
                Ok(json!({"windows":[]}))
            })
            .unwrap();
        assert_eq!(
            desktop
                .session
                .lock()
                .unwrap()
                .as_ref()
                .unwrap()
                .accessibility_revision,
            1
        );
        let focus = json!({"action":"focus","sessionId":"s","id":"0x01"});
        assert!(
            desktop
                .windows_with(&focus, |_, _, _, _| Err("failed".into()))
                .is_err()
        );
        assert_eq!(
            desktop
                .session
                .lock()
                .unwrap()
                .as_ref()
                .unwrap()
                .accessibility_revision,
            1
        );
        desktop
            .windows_with(&focus, |_, _, _, _| {
                assert!(desktop.session.try_lock().is_err());
                Ok(json!({"focused":true}))
            })
            .unwrap();
        {
            let mut guard = desktop.session.lock().unwrap();
            let session = guard.as_mut().unwrap();
            assert_eq!(session.accessibility_revision, 2);
            session.lease = Lease::Human;
        }
        assert!(
            desktop
                .windows_with(&focus, |_, _, _, _| panic!("stale holder acted"))
                .unwrap_err()
                .contains("lease")
        );
        desktop
            .windows_with(&list, |_, _, _, _| Ok(json!({"windows":[]})))
            .unwrap();
    }

    #[test]
    fn window_arguments_are_closed_and_ids_are_checked() {
        assert_eq!(
            parse(&json!({"action":"list","sessionId":"s"})).unwrap().1,
            Request::List
        );
        assert_eq!(
            parse(&json!({"action":"focus","sessionId":"s","id":"0x01a00007"}))
                .unwrap()
                .1,
            Request::Focus("0x01a00007")
        );
        let error = |value: Value| parse(&value).err().unwrap_or_default();
        assert!(error(json!({"action":"list"})).contains("desktop_status"));
        assert!(error(json!({"action":"close","sessionId":"s"})).contains("desktop_windows list"));
        assert!(
            error(json!({"action":"close","sessionId":"s","id":"1;rm"})).contains("0x01a00007")
        );
        assert!(error(json!({"action":"minimize","sessionId":"s"})).contains("`focus`"));
        assert!(
            error(json!({"action":"list","sessionId":"s","title":"x"})).contains("only action")
        );
    }

    #[test]
    fn wmctrl_listing_keeps_pinned_apps_but_excludes_panels_by_type() {
        let output = "0x00e00003 -1 0    0    1280 800  xfdesktop.Xfdesktop  host Desktop\n\
                      0x01a00007 -1 320  200  640  400  mousepad.Mousepad  host Untitled 1 - Mousepad\n";
        assert_eq!(parse_list(output).len(), 2);
        let windows = application_windows(parse_list(output), |id| {
            Ok(if id == "0x00e00003" {
                "_NET_WM_WINDOW_TYPE(ATOM) = _NET_WM_WINDOW_TYPE_DESKTOP".into()
            } else {
                "_NET_WM_WINDOW_TYPE(ATOM) = _NET_WM_WINDOW_TYPE_NORMAL".into()
            })
        })
        .unwrap();
        assert_eq!(windows.len(), 1);
        assert_eq!(windows[0]["id"], "0x01a00007");
        assert_eq!(windows[0]["title"], "Untitled 1 - Mousepad");
        assert_eq!(windows[0]["app"], "mousepad.Mousepad");
        assert_eq!(windows[0]["x"], 0.25);
        assert_eq!(windows[0]["height"], 0.5);
        assert!(application_windows(parse_list(output), |_| Err("display closed".into())).is_err());
        assert!(
            application_windows(Vec::new(), |_| panic!("no windows"))
                .unwrap()
                .is_empty()
        );
        assert!(
            application_windows(parse_list(output), |_| Ok(
                "_NET_WM_WINDOW_TYPE(ATOM) = _NET_WM_WINDOW_TYPE_DOCK".into()
            ))
            .unwrap()
            .is_empty()
        );
    }

    #[test]
    fn stacking_orders_listed_windows_bottom_to_top() {
        let order = [0xe00003, 0x1a00007, 0x2200004];
        let windows = vec![
            json!({"id": "0x02200004", "title": "Files"}),
            json!({"id": "0x01a00007", "title": "Mousepad"}),
            json!({"id": "0x03300001", "title": "Gone"}),
        ];
        let titles: Vec<Value> = order_by_stacking(windows, &order)
            .into_iter()
            .map(|window| window["title"].clone())
            .collect();
        assert_eq!(titles, ["Mousepad", "Files"]);
    }

    #[test]
    fn x11_commands_drain_large_window_trees() {
        const DISPLAY: &str = "glass-large-window-tree-test";
        let tree = "x".repeat(256 * 1024);
        if std::env::var("DISPLAY").as_deref() == Ok(DISPLAY) {
            println!("{tree}");
            return;
        }
        let output = x11_command(
            std::env::current_exe().unwrap().to_str().unwrap(),
            DISPLAY,
            Path::new("/nonexistent-xauthority"),
            &[
                "--exact",
                "desktop::windows::tests::x11_commands_drain_large_window_trees",
                "--nocapture",
            ],
        )
        .unwrap();
        assert!(output.contains(&tree));
    }

    #[test]
    fn root_tree_reader_accepts_legacy_titles_on_unrelated_windows() {
        const DISPLAY: &str = "glass-legacy-window-tree-test";
        const TREE: &[u8] = b"  Root window id: 0xff\n     3 children:\n     0x3 \"Caf\xe9\" unrelated popup\n     0x2 frame\n        0x20 managed client\n     0x1 managed client\nxwininfo: Window id: 0x3 \"Caf\xe9\"\nAbsolute upper-left X: 0\nAbsolute upper-left Y: 0\nWidth: 200\nHeight: 100\nOverride Redirect State: yes\nMap State: IsViewable\nClass: InputOutput\n";
        if std::env::var("DISPLAY").as_deref() == Ok(DISPLAY) {
            std::io::Write::write_all(&mut std::io::stdout(), TREE).unwrap();
            return;
        }
        let output = x11_command_bytes(
            std::env::current_exe().unwrap().to_str().unwrap(),
            DISPLAY,
            Path::new("/nonexistent-xauthority"),
            &["--exact", "desktop::windows::tests::root_tree_reader_accepts_legacy_titles_on_unrelated_windows", "--nocapture"],
        ).unwrap();
        assert!(std::str::from_utf8(&output).is_err());
        let geometry = x11_command_lossy(
            std::env::current_exe().unwrap().to_str().unwrap(),
            DISPLAY,
            Path::new("/nonexistent-xauthority"),
            &["--exact", "desktop::windows::tests::root_tree_reader_accepts_legacy_titles_on_unrelated_windows", "--nocapture"],
        ).unwrap();
        assert!(geometry.contains("Caf\u{fffd}"));
        let stacked = include_popup_occluders(
            vec![json!({"id":"0x20"}), json!({"id":"0x1"})],
            &output,
            0,
            |id| {
                assert_eq!(id, 3);
                Ok(geometry.clone())
            },
        )
        .unwrap();
        assert_eq!(
            stacked.iter().filter_map(window_number).collect::<Vec<_>>(),
            [1, 0x20, 3]
        );
        assert_eq!(stacked[2]["occluderOnly"], true);
    }

    #[test]
    fn popup_process_ids_use_the_popup_or_its_client_leader() {
        assert_eq!(
            popup_process_id(3, |id| {
                assert_eq!(id, 3);
                Ok(
                    "_NET_WM_PID(CARDINAL) = 11\nWM_CLIENT_LEADER(WINDOW): window id # 0x4\n"
                        .into(),
                )
            })
            .unwrap(),
            Some(11)
        );
        assert_eq!(
            popup_process_id(3, |id| {
                Ok(match id {
                    3 => "_NET_WM_PID: not found.\nWM_CLIENT_LEADER(WINDOW): window id # 0x4\n",
                    4 => "_NET_WM_PID(CARDINAL) = 11\n",
                    _ => panic!("unexpected window"),
                }
                .into())
            })
            .unwrap(),
            Some(11)
        );
        for output in [
            "",
            "_NET_WM_PID(CARDINAL) = 0",
            "_NET_WM_PID(CARDINAL) = -1",
            "WM_CLIENT_LEADER(WINDOW): window id # 0x3",
            "WM_CLIENT_LEADER(WINDOW): window id # 0x0",
            "WM_CLIENT_LEADER(WINDOW): window id # invalid",
        ] {
            assert_eq!(popup_process_id(3, |_| Ok(output.into())).unwrap(), None);
        }
        assert!(popup_process_id(3, |_| Err("closed".into())).is_err());
        assert!(
            popup_process_id(3, |id| if id == 3 {
                Ok("WM_CLIENT_LEADER(WINDOW): window id # 0x4".into())
            } else {
                Err("closed leader".into())
            })
            .is_err()
        );
    }

    #[test]
    fn popup_occluders_follow_root_stacking_without_including_managed_frames() {
        let tree = "  Root window id: 0xff\n     5 children:\n     0x20 frame\n        0x2 client\n     0x3 popup\n     0x10 frame\n        0x11 wrapper\n           0x1 client\n     0x4 popup\n     0x5 hidden\n";
        let windows = vec![json!({"id":"0x1"}), json!({"id":"0x2"})];
        let geometry = "Absolute upper-left X: -10\nAbsolute upper-left Y: 50\nWidth: 200\nHeight: 100\nOverride Redirect State: yes\nMap State: IsViewable\nClass: InputOutput\n";
        let stacked = include_popup_occluders(windows, tree.as_bytes(), 0, |id| {
            assert!([3, 4, 5].contains(&id), "managed frames are not occluders");
            Ok(if id == 5 {
                geometry.replace("IsViewable", "IsUnMapped")
            } else {
                geometry.into()
            })
        })
        .unwrap();
        let ids = stacked.iter().filter_map(window_number).collect::<Vec<_>>();
        assert_eq!(ids, [4, 1, 3, 2]);
        assert_eq!(stacked[2]["visible"], true);
        assert_eq!(stacked[2]["occluderOnly"], true);
        assert_eq!(stacked[2]["x"], -10.0 / WIDTH as f64);
        assert_eq!(stacked[2]["width"], 200.0 / WIDTH as f64);
        assert!(stacked[2]["pid"].is_null());
    }

    #[test]
    fn popup_occluders_require_viewable_output_windows_and_propagate_errors() {
        let tree = "     0x1 popup\n";
        let geometry = "Absolute upper-left X: 0\nAbsolute upper-left Y: 0\nWidth: 100\nHeight: 100\nOverride Redirect State: yes\nMap State: IsViewable\nClass: InputOutput\n";
        for excluded in [
            geometry.replace("yes", "no"),
            geometry.replace("IsViewable", "IsUnviewable"),
            geometry.replace("IsViewable", "IsUnMapped"),
            geometry.replace("InputOutput", "InputOnly"),
        ] {
            assert!(
                include_popup_occluders(vec![], tree.as_bytes(), 0, |_| Ok(excluded.clone()))
                    .unwrap()
                    .is_empty()
            );
        }
        assert!(
            include_popup_occluders(vec![], b"", 0, |_| panic!("no windows"))
                .unwrap()
                .is_empty()
        );
        assert!(
            include_popup_occluders(vec![], tree.as_bytes(), 0, |_| Err("closed".into())).is_err()
        );
        assert!(
            include_popup_occluders(vec![], tree.as_bytes(), 0, |_| Ok(
                geometry.replace("Width: 100", "")
            ))
            .is_err()
        );
        assert!(
            include_popup_occluders(vec![json!({"id":"0x2"})], tree.as_bytes(), 0, |_| {
                panic!("missing client must fail closed")
            })
            .unwrap_err()
            .contains("root window tree")
        );
    }

    #[test]
    fn stack_metadata_preserves_negative_origins_and_adjusts_for_frames() {
        let mut window = json!({});
        let geometry = "  Absolute upper-left X: -100\n Absolute upper-left Y: -20\n Width: 800\n Height: 600\n Map State: IsViewable\n";
        let properties = "_NET_WM_PID(CARDINAL) = 123\n_NET_WM_DESKTOP(CARDINAL) = 2\n_NET_WM_STATE(ATOM) = \n_NET_FRAME_EXTENTS(CARDINAL) = 5, 7, 30, 9\n";
        apply_stack_metadata(&mut window, properties, geometry, 2).unwrap();
        assert_eq!(window["x"], -105.0 / WIDTH as f64);
        assert_eq!(window["y"], -50.0 / HEIGHT as f64);
        assert_eq!(window["width"], 812.0 / WIDTH as f64);
        assert_eq!(window["height"], 639.0 / HEIGHT as f64);
        assert_eq!(window["pid"], 123);
        assert_eq!(window["visible"], true);
        assert!(apply_stack_metadata(&mut window, properties, "", 2).is_err());
        assert!(
            apply_stack_metadata(
                &mut window,
                properties,
                &geometry.replace("Width: 800", "Width: 0"),
                2
            )
            .is_err()
        );
    }

    #[test]
    fn stack_metadata_filters_hidden_unmapped_and_other_workspaces_but_keeps_pinned() {
        let mut window = json!({});
        let geometry = "Absolute upper-left X: 0\nAbsolute upper-left Y: 0\nWidth: 100\nHeight: 100\nMap State: IsViewable";
        for (desktop, state, mapped, visible) in [
            (2, "", "IsViewable", true),
            (1, "", "IsViewable", false),
            (-1, "", "IsViewable", true),
            (u32::MAX as i64, "", "IsViewable", true),
            (2, "_NET_WM_STATE_HIDDEN", "IsViewable", false),
            (2, "", "IsUnMapped", false),
        ] {
            let properties =
                format!("_NET_WM_DESKTOP(CARDINAL) = {desktop}\n_NET_WM_STATE(ATOM) = {state}");
            apply_stack_metadata(
                &mut window,
                &properties,
                &geometry.replace("IsViewable", mapped),
                2,
            )
            .unwrap();
            assert_eq!(window["visible"], visible, "{properties} {mapped}");
        }
        apply_stack_metadata(&mut window, "", geometry, 2).unwrap();
        assert_eq!(window["visible"], false);
        assert!(window["pid"].is_null());
    }
}

/// Drives zoom, windows and files through the real manager path when a
/// managed desktop is already running (for example after `gc desktop quick`).
#[cfg(test)]
mod managed_tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn desktop_additions_reach_a_running_managed_desktop() {
        if std::env::var_os("GLASS_E2E").is_none() || !crate::desktop::service_running() {
            return;
        }
        let status = Desktop::agent_status().unwrap();
        let Some(session_id) = status["sessionId"].as_str() else {
            return;
        };
        let region = json!({"x":0.0,"y":0.0,"width":0.25,"height":0.25});
        let zoomed = Desktop::agent_frame(session_id, &region).unwrap();
        assert_eq!(zoomed["imageWidth"], 1280, "{zoomed}");
        assert_eq!(zoomed["region"], region);
        assert!(zoomed["jpeg"].as_str().is_some_and(|jpeg| jpeg.len() > 100));
        let full = Desktop::agent_frame(session_id, &Value::Null).unwrap();
        assert!(full.get("region").is_none());

        for action in [
            json!({"action":"pointer-double-click","sessionId":session_id,"x":0.6,"y":0.6}),
            json!({"action":"pointer-drag","sessionId":session_id,"x":0.6,"y":0.6,"toX":0.7,"toY":0.7}),
        ] {
            let sent = Desktop::agent_input(&action).unwrap();
            assert_eq!(sent["sent"], true, "{sent}");
        }
        let bad_drag = Desktop::agent_input(
            &json!({"action":"pointer-drag","sessionId":session_id,"x":0.6,"y":0.6}),
        )
        .err()
        .unwrap_or_default();
        assert!(bad_drag.contains("toX"), "{bad_drag}");

        let listed =
            Desktop::agent_windows(&json!({"action":"list","sessionId":session_id})).unwrap();
        assert!(listed["windows"].is_array(), "{listed}");
        let missing = Desktop::agent_windows(
            &json!({"action":"focus","sessionId":session_id,"id":"0x7fffffff"}),
        )
        .err()
        .unwrap_or_default();
        assert!(missing.contains("action list"), "{missing}");

        let name = format!("glass-files-{}.txt", std::process::id());
        let workspace = PathBuf::from(status["workspaceRoot"].as_str().unwrap());
        std::fs::write(workspace.join(&name), "desktop transfer").unwrap();
        let imported = Desktop::agent_files(
            &json!({"action":"import","sessionId":session_id,"path":name}),
            &workspace,
        )
        .unwrap();
        let exported = Desktop::agent_files(
            &json!({"action":"export","sessionId":session_id,"name":name}),
            &workspace,
        )
        .unwrap();
        let path = workspace.join(exported["path"].as_str().unwrap());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "desktop transfer");
        let _ = std::fs::remove_file(imported["desktopPath"].as_str().unwrap());
        let _ = std::fs::remove_file(path);
        let _ = std::fs::remove_file(workspace.join(&name));
        eprintln!(
            "zoom, {} windows and file transfer verified on managed session {session_id}",
            listed["windows"].as_array().unwrap().len()
        );
    }
}

/// Opt-in with `GLASS_E2E=1`; needs `Xvfb`, `xfwm4`, `wmctrl` and `xev`.
#[cfg(test)]
mod xvfb_tests {
    use super::*;
    use std::time::{Duration, Instant};

    /// Tests that mask GLASS_WMCTRL run one at a time.
    fn wmctrl_env_lock() -> std::sync::MutexGuard<'static, ()> {
        static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
        LOCK.lock().unwrap_or_else(|e| e.into_inner())
    }

    struct WmctrlEnvReset;

    impl Drop for WmctrlEnvReset {
        fn drop(&mut self) {
            // SAFETY: the holding test still owns wmctrl_env_lock here.
            unsafe {
                std::env::remove_var("GLASS_WMCTRL");
            }
        }
    }

    struct Kill(std::process::Child);

    impl Drop for Kill {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    fn spawn(display: &str, program: &str, args: &[&str], stdout: Stdio) -> Kill {
        spawn_auth(display, program, args, stdout, None)
    }

    fn spawn_auth(
        display: &str,
        program: &str,
        args: &[&str],
        stdout: Stdio,
        xauthority: Option<&str>,
    ) -> Kill {
        let mut command = Command::new(program);
        command
            .args(args)
            .env("DISPLAY", display)
            .stdout(stdout)
            .stderr(Stdio::null());
        if let Some(xauthority) = xauthority {
            command.env("XAUTHORITY", xauthority);
        }
        Kill(
            command
                .spawn()
                .unwrap_or_else(|error| panic!("{program} is required: {error}")),
        )
    }

    fn eventually<T>(mut check: impl FnMut() -> Option<T>, what: &str) -> T {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            if let Some(value) = check() {
                return value;
            }
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    /// Write a real MIT-MAGIC-COOKIE-1 entry for the display through xauth, the
    /// same arrangement the managed desktop uses, and hand back the file.
    fn xauthority_file(number: u32) -> (std::path::PathBuf, [u8; 16]) {
        let path = std::env::temp_dir().join(format!("glass-test-xauth-{number}"));
        let _ = std::fs::remove_file(&path);
        let key = format!("{:016x}{:016x}", std::process::id(), number);
        let status = Command::new("xauth")
            .args([
                "-f",
                &path.to_string_lossy(),
                "add",
                &format!(":{number}"),
                ".",
                &key,
            ])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .unwrap_or_else(|error| panic!("xauth is required: {error}"));
        assert!(status.success(), "xauth add failed");
        let mut cookie = [0u8; 16];
        for (index, pair) in key.as_bytes().chunks(2).enumerate().take(16) {
            cookie[index] = u8::from_str_radix(std::str::from_utf8(pair).unwrap(), 16).unwrap();
        }
        (path, cookie)
    }

    /// Focus and close must work through EWMH client messages when wmctrl is
    /// absent from PATH; wmctrl is only a fallback for missing libX11.
    #[test]
    fn windows_focus_and_close_need_no_wmctrl() {
        if std::env::var_os("GLASS_E2E").is_none() {
            return;
        }
        let _serial = wmctrl_env_lock();
        // SAFETY: serialized by wmctrl_env_lock; no other test reads GLASS_WMCTRL.
        unsafe {
            std::env::set_var("GLASS_WMCTRL", "wmctrl-absent-for-glass-test");
        }
        let reset = WmctrlEnvReset;
        let number = 940 + std::process::id() % 40;
        let display = format!(":{number}");
        let geometry = format!("{WIDTH}x{HEIGHT}x24");
        let (xauthority_path, _cookie) = xauthority_file(number);
        let auth = xauthority_path.to_string_lossy().to_string();
        let _xvfb = spawn(
            &display,
            "Xvfb",
            &[
                &display,
                "-nolisten",
                "tcp",
                "-screen",
                "0",
                &geometry,
                "-auth",
                &auth,
            ],
            Stdio::null(),
        );
        let socket = format!("/tmp/.X11-unix/X{number}");
        eventually(|| Path::new(&socket).exists().then_some(()), "Xvfb");
        let _wm = spawn_auth(
            &display,
            "xfwm4",
            &["--compositor=off"],
            Stdio::null(),
            Some(&auth),
        );
        let _message = spawn_auth(
            &display,
            "xmessage",
            &["-title", "GlassNoWmctrl", "no wmctrl here"],
            Stdio::null(),
            Some(&auth),
        );
        let xauthority = xauthority_path.as_path();
        let id = eventually(
            || {
                run(&display, xauthority, "s", Request::List).ok()?["windows"]
                    .as_array()?
                    .iter()
                    .find(|window| window["title"] == "GlassNoWmctrl")
                    .and_then(|window| window["id"].as_str().map(str::to_owned))
            },
            "the xmessage window in the wmctrl-free list",
        );
        let focused = run(&display, xauthority, "s", Request::Focus(&id))
            .unwrap_or_else(|error| panic!("focus must succeed without wmctrl: {error}"));
        assert_eq!(focused["focused"], true);
        let closed = run(&display, xauthority, "s", Request::Close(&id))
            .unwrap_or_else(|error| panic!("close must succeed without wmctrl: {error}"));
        assert_eq!(closed["closed"], true);
        drop(reset);
    }

    /// `desktop_input` pointer-click sends the left button when no button is
    /// named, so one-click automation needs no extra argument.
    #[test]
    fn pointer_click_defaults_to_the_left_button() {
        if std::env::var_os("GLASS_E2E").is_none() {
            return;
        }
        let number = 980 + std::process::id() % 20;
        let display = format!(":{number}");
        let geometry = format!("{WIDTH}x{HEIGHT}x24");
        let (xauthority_path, cookie) = xauthority_file(number);
        let auth = xauthority_path.to_string_lossy().to_string();
        let _xvfb = spawn(
            &display,
            "Xvfb",
            &[
                &display,
                "-nolisten",
                "tcp",
                "-screen",
                "0",
                &geometry,
                "-auth",
                &auth,
            ],
            Stdio::null(),
        );
        let socket = format!("/tmp/.X11-unix/X{number}");
        eventually(|| Path::new(&socket).exists().then_some(()), "Xvfb");
        let _wm = spawn_auth(
            &display,
            "xfwm4",
            &["--compositor=off"],
            Stdio::null(),
            Some(&auth),
        );
        let log = std::env::temp_dir().join(format!("glass-xev-default-{number}.log"));
        let _xev = spawn_auth(
            &display,
            "stdbuf",
            &[
                "-o0",
                "xev",
                "-event",
                "mouse",
                "-geometry",
                "400x300+200+150",
                "-name",
                "GlassDefaultButton",
            ],
            Stdio::from(std::fs::File::create(&log).unwrap()),
            Some(&auth),
        );
        let xauthority = xauthority_path.as_path();
        let probe = eventually(
            || {
                run(&display, xauthority, "s", Request::List).ok()?["windows"]
                    .as_array()?
                    .iter()
                    .find(|window| window["title"] == "GlassDefaultButton")
                    .cloned()
            },
            "the xev window in desktop_windows list",
        );
        let x = probe["x"].as_f64().unwrap() + probe["width"].as_f64().unwrap() / 2.0;
        let y = probe["y"].as_f64().unwrap() + probe["height"].as_f64().unwrap() / 2.0;
        // No "button" key at all: the click must land as the left button. The
        // window may still be reparenting when the test gets here, so click
        // again while waiting for xev to log the press.
        let events = eventually(
            || {
                super::super::input::inject(
                    &display,
                    &cookie,
                    "pointer-click",
                    &json!({"x": x, "y": y}),
                )
                .unwrap();
                let text = std::fs::read_to_string(&log).ok()?;
                (text.contains("ButtonPress")).then_some(text)
            },
            "xev button press",
        );
        // xev wraps event details onto continuation lines, so match across the
        // line boundary.
        let flat = events.replace('\n', " ");
        let press = flat.split("ButtonPress").nth(1).unwrap_or_default();
        assert!(
            press[..press.len().min(240)].contains("button 1"),
            "expected left button press: {press}"
        );
    }

    #[test]
    fn windows_drag_and_double_click_work_on_a_virtual_x11_display() {
        if std::env::var_os("GLASS_E2E").is_none() {
            return;
        }
        let number = 900 + std::process::id() % 40;
        let display = format!(":{number}");
        let geometry = format!("{WIDTH}x{HEIGHT}x24");
        let (xauthority_path, cookie) = xauthority_file(number);
        let auth = xauthority_path.to_string_lossy().to_string();
        let _xvfb = spawn(
            &display,
            "Xvfb",
            &[
                &display,
                "-nolisten",
                "tcp",
                "-screen",
                "0",
                &geometry,
                "-auth",
                &auth,
            ],
            Stdio::null(),
        );
        let socket = format!("/tmp/.X11-unix/X{number}");
        eventually(|| Path::new(&socket).exists().then_some(()), "Xvfb");
        let _wm = spawn_auth(
            &display,
            "xfwm4",
            &["--compositor=off"],
            Stdio::null(),
            Some(&auth),
        );
        let log = std::env::temp_dir().join(format!("glass-xev-{number}.log"));
        let _xev = spawn_auth(
            &display,
            "stdbuf",
            &[
                "-o0",
                "xev",
                "-event",
                "mouse",
                "-geometry",
                "400x300+200+150",
                "-name",
                "GlassProbe",
            ],
            Stdio::from(std::fs::File::create(&log).unwrap()),
            Some(&auth),
        );
        let xauthority = xauthority_path.as_path();
        let list = || run(&display, xauthority, "s", Request::List).ok();
        let probe = eventually(
            || {
                list()?["windows"]
                    .as_array()?
                    .iter()
                    .find(|window| window["title"] == "GlassProbe")
                    .cloned()
            },
            "the xev window in desktop_windows list",
        );
        let id = probe["id"].as_str().unwrap().to_owned();
        let focused = run(&display, xauthority, "s", Request::Focus(&id)).unwrap();
        assert_eq!(focused["focused"], true);
        let missing = run(&display, xauthority, "s", Request::Focus("0x7fffffff"))
            .err()
            .unwrap();
        assert!(missing.contains("action list"), "{missing}");

        let center = |axis: &str, size: &str| {
            probe[axis].as_f64().unwrap() + probe[size].as_f64().unwrap() / 2.0
        };
        let (x, y) = (center("x", "width"), center("y", "height"));
        super::super::input::inject(
            &display,
            &cookie,
            "pointer-double-click",
            &json!({"x": x, "y": y}),
        )
        .unwrap();
        super::super::input::inject(
            &display,
            &cookie,
            "pointer-triple-click",
            &json!({"x": x, "y": y}),
        )
        .unwrap();
        super::super::input::inject(
            &display,
            &cookie,
            "pointer-drag",
            &json!({"x": x - 0.05, "y": y, "toX": x + 0.05, "toY": y + 0.05}),
        )
        .unwrap();
        let events = eventually(
            || {
                let text = std::fs::read_to_string(&log).ok()?;
                (text.matches("ButtonRelease").count() >= 6).then_some(text)
            },
            "xev button events",
        );
        assert_eq!(events.matches("ButtonPress").count(), 6, "{events}");
        assert!(events.matches("MotionNotify").count() >= 10, "{events}");

        {
            let _popup = spawn_auth(
                &display,
                "xmessage",
                &[
                    "-title",
                    "GlassPopup",
                    "-xrm",
                    "*overrideRedirect: true",
                    "-geometry",
                    "200x100+200+150",
                    "popup",
                ],
                Stdio::null(),
                Some(&auth),
            );
            let stacked = eventually(
                || {
                    let stacked = stack(&display, xauthority).ok()?;
                    stacked
                        .iter()
                        .any(|window| window["occluderOnly"] == true)
                        .then_some(stacked)
                },
                "the override-redirect popup in the occluder stack",
            );
            let owner = stacked
                .iter()
                .position(|window| window["id"] == id)
                .unwrap();
            assert!(stacked[owner + 1..].iter().any(|window| {
                window["occluderOnly"] == true
                    && super::super::window_covers(
                        window,
                        250.0 / WIDTH as f64,
                        200.0 / HEIGHT as f64,
                    )
            }));
        }

        // xev ignores WM_DELETE_WINDOW, so close a window that honours it.
        let _message = spawn_auth(
            &display,
            "xmessage",
            &["-title", "GlassClose", "close me"],
            Stdio::null(),
            Some(&auth),
        );
        let find = |title: &str| {
            list()?["windows"]
                .as_array()?
                .iter()
                .find(|window| window["title"] == title)
                .and_then(|window| window["id"].as_str().map(str::to_owned))
        };
        let message = eventually(|| find("GlassClose"), "the xmessage window");
        let top = |display: &str| {
            stack(display, xauthority)
                .ok()?
                .iter()
                .rev()
                .find(|window| window["occluderOnly"] != true)
                .and_then(|window| window["title"].as_str().map(str::to_owned))
        };
        eventually(
            || (top(&display)? == "GlassClose").then_some(()),
            "the newest window on top of the stack",
        );
        run(&display, xauthority, "s", Request::Focus(&id)).unwrap();
        eventually(
            || (top(&display)? == "GlassProbe").then_some(()),
            "the focused window on top of the stack",
        );
        let closed = run(&display, xauthority, "s", Request::Close(&message)).unwrap();
        assert_eq!(closed["closed"], true);
        eventually(
            || find("GlassClose").is_none().then_some(()),
            "the xmessage window to close",
        );
        let _ = std::fs::remove_file(&log);
    }
}
