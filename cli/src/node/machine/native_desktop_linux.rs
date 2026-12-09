use super::{Pixels, rgb_from_bgra};
use anyhow::{Context, Result, bail};
use serde_json::Value;
use x11rb::{
    connection::Connection,
    protocol::{Event, xfixes::ConnectionExt as _, xproto::*, xtest::ConnectionExt as _},
    rust_connection::RustConnection,
    wrapper::ConnectionExt as _,
};

fn connect(
    display: nyxid_machine::desktop::Display,
    endpoint: Option<(String, std::path::PathBuf)>,
) -> Result<(RustConnection, usize)> {
    if endpoint.is_none() && display == nyxid_machine::desktop::Display::Secure {
        return Ok(x11rb::connect(None)?);
    }
    let (name, authority) = match endpoint {
        Some(endpoint) => endpoint,
        None => crate::node::machine::dev_display::endpoint()?,
    };
    let number: u16 = name
        .strip_prefix(':')
        .context("Local display required")?
        .parse()?;
    let auth = std::fs::read(authority)?;
    anyhow::ensure!(auth.len() <= 65536, "Xauthority limit exceeded");
    let mut bytes = auth.as_slice();
    while bytes.len() >= 2 {
        bytes = &bytes[2..]; // family
        let mut fields = Vec::new();
        for _ in 0..4 {
            anyhow::ensure!(bytes.len() >= 2, "Invalid Xauthority");
            let len = u16::from_be_bytes([bytes[0], bytes[1]]) as usize;
            anyhow::ensure!(bytes.len() >= len + 2, "Invalid Xauthority");
            fields.push(&bytes[2..2 + len]);
            bytes = &bytes[2 + len..];
        }
        if (fields[1].is_empty() || fields[1] == number.to_string().as_bytes())
            && fields[2] == b"MIT-MAGIC-COOKIE-1"
        {
            let stream =
                std::os::unix::net::UnixStream::connect(format!("/tmp/.X11-unix/X{number}"))?;
            let (stream, _) = x11rb::rust_connection::DefaultStream::from_unix_stream(stream)?;
            return Ok((
                RustConnection::connect_to_stream_with_auth_info(
                    stream,
                    0,
                    fields[2].to_vec(),
                    fields[3].to_vec(),
                )?,
                0,
            ));
        }
    }
    bail!("Developer display cookie unavailable")
}

pub struct Capture {
    connection: RustConnection,
    root: Window,
}
impl Capture {
    pub fn for_display(
        display: nyxid_machine::desktop::Display,
        endpoint: Option<(String, std::path::PathBuf)>,
    ) -> Result<Self> {
        // The supervisor owns the browser's Xauthority; no DISPLAY/cookie is
        // passed to agent command children. Capture and input use separate X
        // connections, so an outstanding GetImage never blocks owner input.
        let (connection, screen) = connect(display, endpoint)?;
        let root = connection.setup().roots[screen].root;
        connection.xfixes_query_version(5, 0)?.reply()?;
        Ok(Self { connection, root })
    }
    pub fn capture(&mut self) -> Result<Option<Pixels>> {
        let geometry = self.connection.get_geometry(self.root)?.reply()?;
        let width = u32::from(geometry.width);
        let height = u32::from(geometry.height);
        anyhow::ensure!(
            width <= 7680 && height <= 4320,
            "desktop dimensions exceed the 8K capture limit"
        );
        let frame = self
            .connection
            .get_image(
                ImageFormat::Z_PIXMAP,
                self.root,
                0,
                0,
                geometry.width,
                geometry.height,
                u32::MAX,
            )?
            .reply()?;
        let mut rgb = rgb_from_bgra(width, height, width as usize * 4, &frame.data)?;
        // XGetImage excludes the hardware cursor. Composite XFixes' premultiplied
        // cursor in memory so both human and agent motion remain visible.
        let cursor = self.connection.xfixes_get_cursor_image()?.reply()?;
        for cy in 0..i32::from(cursor.height) {
            for cx in 0..i32::from(cursor.width) {
                let x = i32::from(cursor.x) - i32::from(cursor.xhot) + cx;
                let y = i32::from(cursor.y) - i32::from(cursor.yhot) + cy;
                if x < 0 || y < 0 || x >= width as i32 || y >= height as i32 {
                    continue;
                }
                let p = cursor.cursor_image[(cy * i32::from(cursor.width) + cx) as usize];
                let alpha = (p >> 24) & 255;
                let offset = (y as usize * width as usize + x as usize) * 3;
                for (channel, shift) in [16, 8, 0].into_iter().enumerate() {
                    rgb[offset + channel] = (((p >> shift) & 255)
                        + (u32::from(rgb[offset + channel]) * (255 - alpha) / 255))
                        .min(255) as u8;
                }
            }
        }
        Ok(Some(
            Pixels {
                width,
                height,
                screen: [f64::from(width), f64::from(height)],
                rgb,
            }
            .bounded(),
        ))
    }
}

pub struct Input {
    connection: RustConnection,
    root: Window,
    display: nyxid_machine::desktop::Display,
    endpoint: Option<(String, std::path::PathBuf)>,
    authority: Option<(tokio::sync::watch::Receiver<u64>, u64)>,
    stopped: Option<tokio::sync::watch::Receiver<bool>>,
    last_button_press: Option<super::drag::LastButtonPress>,
    last_hotkey_at: Option<std::time::Instant>,
}
impl Input {
    pub fn for_display(
        display: nyxid_machine::desktop::Display,
        endpoint: Option<(String, std::path::PathBuf)>,
    ) -> Result<Self> {
        let (connection, screen) = connect(display, endpoint.clone())?;
        let root = connection.setup().roots[screen].root;
        connection.xtest_get_version(2, 2)?.reply()?;
        Ok(Self {
            connection,
            root,
            display,
            endpoint,
            authority: None,
            stopped: None,
            last_button_press: None,
            last_hotkey_at: None,
        })
    }
    pub fn stop_when(&mut self, stopped: Option<tokio::sync::watch::Receiver<bool>>) {
        self.stopped = stopped;
    }
    fn check_authority(&self) -> Result<()> {
        if self.stopped.as_ref().is_some_and(|s| *s.borrow()) {
            bail!("machine turn stopped");
        }
        if self
            .authority
            .as_ref()
            .is_none_or(|(control, revision)| *control.borrow() != *revision)
        {
            bail!("desktop controller changed");
        }
        Ok(())
    }
    fn raw_event(&self, kind: u8, detail: u8, x: i16, y: i16) -> Result<()> {
        self.connection
            .xtest_fake_input(kind, detail, 0, self.root, x, y, 0)?
            .check()?;
        Ok(())
    }
    fn event(&self, kind: u8, detail: u8, x: i16, y: i16) -> Result<()> {
        self.check_authority()?;
        self.raw_event(kind, detail, x, y)
    }
    fn point(&self, args: &Value, x: &str, y: &str) -> Result<(i16, i16)> {
        let x = args[x].as_f64().context("missing pointer x")? as i16;
        let y = args[y].as_f64().context("missing pointer y")? as i16;
        self.event(MOTION_NOTIFY_EVENT, 0, x, y)?;
        Ok((x, y))
    }
    fn stroke(&self, code: u8) -> Result<()> {
        self.event(KEY_PRESS_EVENT, code, 0, 0)?;
        self.event(KEY_RELEASE_EVENT, code, 0, 0)
    }
    fn keycode(&self, key: &str) -> Result<u8> {
        let symbol = match key {
            "CTRL" | "CONTROL" => 0xffe3,
            "SHIFT" => 0xffe1,
            "ALT" => 0xffe9,
            "META" | "SUPER" => 0xffeb,
            "ENTER" | "RETURN" => 0xff0d,
            "TAB" => 0xff09,
            "ESC" | "ESCAPE" => 0xff1b,
            "BACKSPACE" => 0xff08,
            "DELETE" => 0xffff,
            "LEFT" => 0xff51,
            "UP" => 0xff52,
            "RIGHT" => 0xff53,
            "DOWN" => 0xff54,
            "HOME" => 0xff50,
            "END" => 0xff57,
            "PAGEUP" => 0xff55,
            "PAGEDOWN" => 0xff56,
            "SPACE" => 0x20,
            name if name.len() == 1 => u32::from(name.to_ascii_lowercase().as_bytes()[0]),
            name if name.starts_with('F') => {
                0xffbd
                    + name[1..]
                        .parse::<u32>()
                        .ok()
                        .filter(|v| (1..=24).contains(v))
                        .context("unsupported key")?
            }
            _ => bail!("unsupported key"),
        };
        let setup = self.connection.setup();
        let map = self
            .connection
            .get_keyboard_mapping(setup.min_keycode, setup.max_keycode - setup.min_keycode + 1)?
            .reply()?;
        map.keysyms
            .chunks(map.keysyms_per_keycode as usize)
            .position(|codes| codes.contains(&symbol))
            .map(|index| index as u8 + setup.min_keycode)
            .context("key unavailable")
    }
    fn send_ctrl_v(&self) -> Result<()> {
        let ctrl = self.keycode("CTRL")?;
        let v = self.keycode("v")?;
        self.event(KEY_PRESS_EVENT, ctrl, 0, 0)?;
        let stroke_result = self.stroke(v);
        // Release Control even when authority is lost mid-stroke so the human
        // never inherits a stuck modifier.
        let release_result: Result<()> = (|| {
            self.connection
                .xtest_fake_input(KEY_RELEASE_EVENT, ctrl, 0, self.root, 0, 0, 0)?
                .check()?;
            Ok(())
        })();
        let _ = self.connection.flush();
        stroke_result?;
        release_result?;
        Ok(())
    }

    fn paste_via_clipboard(&self, bytes: &[u8]) -> Result<()> {
        super::clipboard::check_payload_size(bytes)?;
        self.check_authority()?;
        let (clipboard_conn, screen) = connect(self.display, self.endpoint.clone())?;
        let clipboard_root = clipboard_conn.setup().roots[screen].root;
        let window = clipboard_conn.generate_id()?;
        clipboard_conn
            .create_window(
                x11rb::COPY_DEPTH_FROM_PARENT,
                window,
                clipboard_root,
                0,
                0,
                1,
                1,
                0,
                WindowClass::INPUT_OUTPUT,
                x11rb::COPY_FROM_PARENT,
                &CreateWindowAux::new(),
            )?
            .check()?;

        let mut ownership_claimed = false;
        let mut ownership_lost = false;
        let mut clipboard_atom: Option<Atom> = None;

        let paste_result = (|| -> Result<()> {
            let intern = |name: &[u8]| -> Result<Atom> {
                Ok(clipboard_conn.intern_atom(false, name)?.reply()?.atom)
            };
            let atoms = super::clipboard::SelectionAtoms {
                clipboard: intern(b"CLIPBOARD")?,
                targets: intern(b"TARGETS")?,
                utf8_string: intern(b"UTF8_STRING")?,
                string: intern(b"STRING")?,
                text: intern(b"TEXT")?,
                atom: Atom::from(AtomEnum::ATOM),
            };
            clipboard_atom = Some(atoms.clipboard);
            clipboard_conn
                .set_selection_owner(window, atoms.clipboard, x11rb::CURRENT_TIME)?
                .check()?;
            let current_owner = clipboard_conn
                .get_selection_owner(atoms.clipboard)?
                .reply()?
                .owner;
            if current_owner != window {
                return Err(super::super::desktop::DesktopInputFailure::PasteNotAccepted.into());
            }
            ownership_claimed = true;
            clipboard_conn.flush()?;

            self.send_ctrl_v()?;

            let send_notify = |req: &SelectionRequestEvent, reply_property: Atom| -> bool {
                let notify = SelectionNotifyEvent {
                    response_type: SELECTION_NOTIFY_EVENT,
                    sequence: 0,
                    time: req.time,
                    requestor: req.requestor,
                    selection: req.selection,
                    target: req.target,
                    property: reply_property,
                };
                let sent = (|| -> Result<()> {
                    clipboard_conn
                        .send_event(false, req.requestor, EventMask::NO_EVENT, notify)?
                        .check()?;
                    Ok(())
                })()
                .is_ok();
                let _ = clipboard_conn.flush();
                sent
            };

            let deadline = std::time::Instant::now() + super::clipboard::CLIPBOARD_DELIVERY_TIMEOUT;
            loop {
                self.check_authority()?;
                let mut progressed = false;
                while let Some(event) = clipboard_conn.poll_for_event()? {
                    progressed = true;
                    match event {
                        Event::SelectionRequest(req) => {
                            let info = super::clipboard::SelectionRequestInfo {
                                owner: req.owner,
                                requestor: req.requestor,
                                selection: req.selection,
                                target: req.target,
                                property: req.property,
                                time: req.time,
                            };
                            match super::clipboard::handle_selection_request(&atoms, window, info) {
                                super::clipboard::SelectionAction::Ignore => {}
                                super::clipboard::SelectionAction::SendTargets {
                                    property,
                                    targets,
                                } => {
                                    let ok = (|| -> Result<()> {
                                        clipboard_conn
                                            .change_property32(
                                                PropMode::REPLACE,
                                                req.requestor,
                                                property,
                                                atoms.atom,
                                                &targets,
                                            )?
                                            .check()?;
                                        Ok(())
                                    })()
                                    .is_ok();
                                    let _ =
                                        send_notify(&req, if ok { property } else { x11rb::NONE });
                                }
                                super::clipboard::SelectionAction::SendText {
                                    property,
                                    target_atom,
                                } => {
                                    let ok = (|| -> Result<()> {
                                        clipboard_conn
                                            .change_property8(
                                                PropMode::REPLACE,
                                                req.requestor,
                                                property,
                                                target_atom,
                                                bytes,
                                            )?
                                            .check()?;
                                        Ok(())
                                    })()
                                    .is_ok();
                                    let sent =
                                        send_notify(&req, if ok { property } else { x11rb::NONE });
                                    if ok && sent {
                                        return Ok(());
                                    }
                                }
                                super::clipboard::SelectionAction::Refuse => {
                                    let _ = send_notify(&req, x11rb::NONE);
                                }
                            }
                        }
                        Event::SelectionClear(clear)
                            if clear.owner == window && clear.selection == atoms.clipboard =>
                        {
                            ownership_lost = true;
                            return Err(
                                super::super::desktop::DesktopInputFailure::PasteNotAccepted.into(),
                            );
                        }
                        _ => {}
                    }
                }
                if std::time::Instant::now() >= deadline {
                    return Err(super::super::desktop::DesktopInputFailure::PasteNotAccepted.into());
                }
                if !progressed {
                    std::thread::sleep(super::clipboard::CLIPBOARD_POLL_SLICE);
                }
            }
        })();

        // Always release clipboard ownership (if still held) and destroy the
        // selection window so pasted bytes are never retained in the remote
        // clipboard and a late Ctrl+V cannot double-insert.
        if ownership_claimed
            && !ownership_lost
            && let Some(clipboard) = clipboard_atom
        {
            let _ = clipboard_conn
                .set_selection_owner(x11rb::NONE, clipboard, x11rb::CURRENT_TIME)
                .map(|cookie| {
                    let _ = cookie.check();
                });
        }
        let _ = clipboard_conn.destroy_window(window).map(|cookie| {
            let _ = cookie.check();
        });
        let _ = clipboard_conn.flush();
        paste_result
    }

    pub fn send(
        &mut self,
        tool: &str,
        args: &Value,
        control: tokio::sync::watch::Receiver<u64>,
        revision: u64,
    ) -> Result<()> {
        self.authority = Some((control, revision));
        let settle = super::input::post_hotkey_settle_delay(
            self.last_hotkey_at,
            tool,
            std::time::Instant::now(),
        );
        if super::input::clears_post_hotkey_settle(tool) {
            self.last_hotkey_at = None;
        }
        super::input::wait_post_hotkey_settle(
            settle,
            || self.check_authority(),
            |delay| {
                std::thread::sleep(delay);
                Ok(())
            },
        )?;
        match tool {
            "move_cursor" => {
                self.point(args, "x", "y")?;
            }
            "click" => {
                let button = super::drag::parse_button(args)?;
                let pos = self.point(args, "x", "y")?;
                for n in 0..super::input::parse_click_count(args) {
                    if n > 0 {
                        super::input::wait_post_hotkey_settle(
                            super::input::MULTI_CLICK_GAP,
                            || self.check_authority(),
                            |delay| {
                                std::thread::sleep(delay);
                                Ok(())
                            },
                        )?;
                    }
                    self.event(BUTTON_PRESS_EVENT, button, 0, 0)?;
                    self.last_button_press = Some(super::drag::LastButtonPress {
                        at: std::time::Instant::now(),
                        button,
                        pos,
                    });
                    self.event(BUTTON_RELEASE_EVENT, button, 0, 0)?;
                }
            }
            "drag" => {
                let plan = super::drag::DragPlan::from_args(args)?
                    .with_double_click_guard(self.last_button_press, std::time::Instant::now());
                let mut pressed_at = None;
                let drag_result = super::drag::execute_drag(
                    &plan,
                    || self.check_authority(),
                    |action| match action {
                        super::drag::DragAction::Move(x, y) => {
                            self.raw_event(MOTION_NOTIFY_EVENT, 0, x, y)
                        }
                        super::drag::DragAction::Press(button) => {
                            self.raw_event(BUTTON_PRESS_EVENT, button, 0, 0)?;
                            pressed_at = Some(std::time::Instant::now());
                            Ok(())
                        }
                        super::drag::DragAction::Release(button) => {
                            let release = self.raw_event(BUTTON_RELEASE_EVENT, button, 0, 0);
                            let _ = self.connection.flush();
                            release
                        }
                        super::drag::DragAction::Sleep(delay) => {
                            std::thread::sleep(delay);
                            Ok(())
                        }
                    },
                );
                if let Some(at) = pressed_at {
                    self.last_button_press = Some(super::drag::LastButtonPress {
                        at,
                        button: plan.button,
                        pos: plan.from,
                    });
                }
                drag_result?;
            }
            "scroll" => {
                self.point(args, "x", "y")?;
                let button = match args["direction"].as_str().unwrap_or("down") {
                    "up" => 4,
                    "down" => 5,
                    "left" => 6,
                    "right" => 7,
                    _ => bail!("unsupported direction"),
                };
                for _ in 0..args["amount"].as_u64().unwrap_or(3).clamp(1, 100) {
                    self.event(BUTTON_PRESS_EVENT, button, 0, 0)?;
                    self.event(BUTTON_RELEASE_EVENT, button, 0, 0)?;
                }
            }
            "press_key" => {
                self.stroke(self.keycode(args["key"].as_str().context("missing key")?)?)?
            }
            "hotkey" => {
                let names = args["keys"]
                    .as_array()
                    .filter(|v| v.len() <= 8)
                    .context("invalid hotkey")?;
                let codes = names
                    .iter()
                    .map(|name| self.keycode(name.as_str().context("invalid key")?))
                    .collect::<Result<Vec<_>>>()?;
                let mut pressed = Vec::new();
                let result = (|| -> Result<()> {
                    for code in &codes {
                        self.event(KEY_PRESS_EVENT, *code, 0, 0)?;
                        pressed.push(*code);
                    }
                    Ok(())
                })();
                for code in pressed.iter().rev() {
                    self.connection
                        .xtest_fake_input(KEY_RELEASE_EVENT, *code, 0, self.root, 0, 0, 0)?
                        .check()?;
                }
                result?;
            }
            "type_text" => {
                let text = args["text"]
                    .as_str()
                    .filter(|s| s.len() <= super::super::desktop::OWNER_TYPE_TEXT_CHUNK_MAX_BYTES)
                    .context("invalid text")?;
                let setup = self.connection.setup();
                let map = self
                    .connection
                    .get_keyboard_mapping(
                        setup.min_keycode,
                        setup.max_keycode - setup.min_keycode + 1,
                    )?
                    .reply()?;
                let width = map.keysyms_per_keycode as usize;
                if let Some(strokes) = super::clipboard::plan_keymap_typing(
                    text,
                    &map.keysyms,
                    width,
                    setup.min_keycode,
                ) {
                    let shift = self.keycode("SHIFT")?;
                    for (code, shifted) in strokes {
                        if shifted {
                            self.event(KEY_PRESS_EVENT, shift, 0, 0)?;
                        }
                        let result = self.stroke(code);
                        if shifted {
                            // Release our modifier even when takeover cancels
                            // typing, so the human never inherits a stuck Shift.
                            self.connection
                                .xtest_fake_input(KEY_RELEASE_EVENT, shift, 0, self.root, 0, 0, 0)?
                                .check()?;
                        }
                        result?;
                    }
                } else {
                    self.paste_via_clipboard(text.as_bytes())?;
                }
            }
            _ => bail!("unsupported owner input"),
        }
        self.connection.flush()?;
        if tool == "hotkey" {
            self.last_hotkey_at = Some(std::time::Instant::now());
        }
        Ok(())
    }
}
