//! Human-only capture: raw pixels never leave this in-memory pipeline except
//! through an authenticated desktop session. Agent observations still use cua.
use anyhow::{Context, Result};
use zeroize::Zeroizing;

#[derive(Clone)]
pub struct Pixels {
    pub width: u32,
    pub height: u32,
    pub screen: [f64; 2],
    pub rgb: Zeroizing<Vec<u8>>,
}

#[cfg(any(target_os = "linux", test))]
impl Pixels {
    fn bounded(self) -> Self {
        let scale = (1920.0 / f64::from(self.width))
            .min(1200.0 / f64::from(self.height))
            .min(1.0);
        if scale == 1.0 {
            return self;
        }
        let width = (f64::from(self.width) * scale) as u32;
        let height = (f64::from(self.height) * scale) as u32;
        let mut rgb = Zeroizing::new(Vec::with_capacity(width as usize * height as usize * 3));
        for y in 0..height {
            for x in 0..width {
                let offset = ((y * self.height / height) as usize * self.width as usize
                    + (x * self.width / width) as usize)
                    * 3;
                rgb.extend_from_slice(&self.rgb[offset..offset + 3]);
            }
        }
        Self {
            width,
            height,
            screen: self.screen,
            rgb,
        }
    }
}

#[cfg(target_os = "linux")]
#[path = "native_desktop_linux.rs"]
mod platform;
#[cfg(target_os = "macos")]
#[path = "native_desktop_macos.rs"]
mod platform;
pub use platform::Capture;
#[cfg(target_os = "linux")]
pub use platform::Input;

/// A JPEG dirty rectangle. The fixed header binds it to the previously sent
/// desktop sequence; a missing base forces a keyframe instead of stale pixels.
pub struct Encoder {
    previous: Option<Pixels>,
}
impl Encoder {
    pub fn new() -> Self {
        Self { previous: None }
    }
    pub fn encode(
        &mut self,
        pixels: Pixels,
        base: u64,
        reset: bool,
    ) -> Result<Option<(Vec<u8>, [f64; 2])>> {
        let width = pixels.width as usize;
        let height = pixels.height as usize;
        let full = reset
            || self
                .previous
                .as_ref()
                .is_none_or(|old| old.width != pixels.width || old.height != pixels.height);
        let (mut left, mut top, mut right, mut bottom) = (width, height, 0, 0);
        if full {
            (left, top, right, bottom) = (0, 0, width, height);
        } else if let Some(old) = &self.previous {
            // Compare 64-pixel tiles with memcmp; merge the dirty tiles into a
            // rectangle. Text edits usually encode only one small band.
            for y in (0..height).step_by(64) {
                for x in (0..width).step_by(64) {
                    let xend = (x + 64).min(width);
                    let yend = (y + 64).min(height);
                    if (y..yend).any(|row| {
                        let span = row * width * 3 + x * 3..row * width * 3 + xend * 3;
                        pixels.rgb[span.clone()] != old.rgb[span]
                    }) {
                        left = left.min(x);
                        top = top.min(y);
                        right = right.max(xend);
                        bottom = bottom.max(yend);
                    }
                }
            }
        }
        if right == 0 {
            return Ok(None);
        }
        let mut rectangle = Zeroizing::new(Vec::with_capacity((right - left) * (bottom - top) * 3));
        for y in top..bottom {
            rectangle.extend_from_slice(
                &pixels.rgb[y * width * 3 + left * 3..y * width * 3 + right * 3],
            );
        }
        let mut encoded = Vec::with_capacity(65536);
        encoded.extend_from_slice(b"NYXD");
        for n in [width, height, left, top, right - left, bottom - top] {
            encoded.extend_from_slice(&u16::try_from(n)?.to_be_bytes());
        }
        encoded.extend_from_slice(&(if full { 0 } else { base }).to_be_bytes());
        jpeg_encoder::Encoder::new(&mut encoded, 70).encode(
            &rectangle,
            (right - left) as u16,
            (bottom - top) as u16,
            jpeg_encoder::ColorType::Rgb,
        )?;
        let screen = pixels.screen;
        self.previous = Some(pixels);
        Ok(Some((encoded, screen)))
    }
}

fn rgb_from_bgra(
    width: u32,
    height: u32,
    stride: usize,
    bytes: &[u8],
) -> Result<Zeroizing<Vec<u8>>> {
    anyhow::ensure!(
        width > 0 && height > 0 && width <= 7680 && height <= 4320,
        "desktop dimensions exceed limit"
    );
    anyhow::ensure!(stride >= width as usize * 4, "invalid pixel stride");
    let mut rgb = Zeroizing::new(Vec::with_capacity(width as usize * height as usize * 3));
    for y in 0..height as usize {
        let row = bytes
            .get(y * stride..y * stride + width as usize * 4)
            .context("invalid pixel buffer")?;
        for pixel in row.as_chunks::<4>().0 {
            rgb.extend_from_slice(&[pixel[2], pixel[1], pixel[0]]);
        }
    }
    Ok(rgb)
}

pub(super) mod input {
    use serde_json::Value;
    use std::time::{Duration, Instant};

    /// `click.count` is the number of physical clicks to emit for one frame
    /// (matching the cua `click` contract). Interactive web/mobile viewers send
    /// one `count: 1` frame per physical press so single, double and triple
    /// clicks emit exact press counts while direct/cua `count: 2..=3` callers
    /// keep their multi-click meaning.
    pub const CLICK_COUNT_MIN: u64 = 1;
    pub const CLICK_COUNT_MAX: u64 = 3;

    /// After a hotkey (e.g. `Ctrl+L`, `Ctrl+F`, `Ctrl+T`), Chromium's Aura UI
    /// forwards the shortcut to the renderer over IPC before running the
    /// browser accelerator that shifts focus (such as `IDC_FOCUS_LOCATION`
    /// focusing the omnibox). Because both renderer and omnibox share one X11
    /// window, XTest/XSync acknowledgement only proves Xvfb queued the event.
    /// Wait only the remaining fraction of this bounded window before the next
    /// keyboard frame so immediate typing lands in the newly focused target
    /// without delaying normal typing or already-spaced input.
    pub const POST_HOTKEY_SETTLE_MS: u64 = 80;

    #[cfg(any(target_os = "linux", test))]
    const AUTHORITY_POLL_SLICE_MS: u64 = 25;

    /// Gap between the press/release pairs of one `count: 2..=3` click frame.
    /// Back-to-back XTest pairs can arrive with one server timestamp, which
    /// Chromium may not count as separate clicks. 30 ms stays well inside the
    /// multi-click window (the same idea as xdotool's default click delay).
    #[cfg(target_os = "linux")]
    pub const MULTI_CLICK_GAP: Duration = Duration::from_millis(30);

    pub fn parse_click_count(args: &Value) -> u64 {
        args["count"]
            .as_u64()
            .unwrap_or(CLICK_COUNT_MIN)
            .clamp(CLICK_COUNT_MIN, CLICK_COUNT_MAX)
    }

    pub fn post_hotkey_settle_delay(
        last_hotkey_at: Option<Instant>,
        tool: &str,
        now: Instant,
    ) -> Duration {
        let Some(at) = last_hotkey_at else {
            return Duration::ZERO;
        };
        if !matches!(tool, "type_text" | "press_key" | "hotkey") {
            return Duration::ZERO;
        }
        Duration::from_millis(POST_HOTKEY_SETTLE_MS)
            .saturating_sub(now.saturating_duration_since(at))
    }

    pub fn clears_post_hotkey_settle(tool: &str) -> bool {
        // Incidental pointer hover (`move_cursor`) or wheel scroll must not
        // cancel a pending post-hotkey settle before the first typed character.
        matches!(
            tool,
            "type_text" | "press_key" | "hotkey" | "click" | "drag"
        )
    }

    #[cfg(any(target_os = "linux", test))]
    pub fn wait_post_hotkey_settle(
        delay: Duration,
        mut check_authority: impl FnMut() -> anyhow::Result<()>,
        mut sleep: impl FnMut(Duration) -> anyhow::Result<()>,
    ) -> anyhow::Result<()> {
        let mut remaining = delay;
        while !remaining.is_zero() {
            check_authority()?;
            let slice = remaining.min(Duration::from_millis(AUTHORITY_POLL_SLICE_MS));
            sleep(slice)?;
            remaining -= slice;
        }
        if !delay.is_zero() {
            check_authority()?;
        }
        Ok(())
    }
}

#[cfg(any(target_os = "linux", test))]
pub(super) mod clipboard {
    use super::super::desktop::{DesktopInputFailure, OWNER_TYPE_TEXT_CHUNK_MAX_BYTES};
    use std::collections::HashMap;
    use std::time::{Duration, Instant};

    /// Maximum single-chunk payload accepted for X11 CLIPBOARD selection insertion.
    /// Matches `OWNER_TYPE_TEXT_CHUNK_MAX_BYTES` so no INCR transfer is needed.
    pub const MAX_CLIPBOARD_BYTES: usize = OWNER_TYPE_TEXT_CHUNK_MAX_BYTES;
    pub const CLIPBOARD_DELIVERY_TIMEOUT: Duration = Duration::from_secs(10);
    // Chromium can read text once and still need the selection after a slow
    // paste or beforeinput handler. No X11 request signals insertion.
    const CLIPBOARD_POST_DELIVERY_MIN: Duration = Duration::from_secs(1);
    pub const CLIPBOARD_POST_DELIVERY_QUIET: Duration = Duration::from_millis(500);
    pub const CLIPBOARD_POST_DELIVERY_MAX: Duration = Duration::from_secs(2);
    const FOLLOWUP_MAX: Duration = Duration::from_secs(5);
    const CHROMIUM_FLOOR: u32 = 4;
    #[cfg(target_os = "linux")]
    pub const CLIPBOARD_POLL_SLICE: Duration = Duration::from_millis(5);

    // XTest acknowledges injection before the focused application processes the events.
    const TYPED_EVENT_ALLOWANCE: Duration = Duration::from_micros(600);
    const MAX_TYPING_ALLOWANCE: Duration = Duration::from_secs(10);

    #[derive(Default)]
    pub struct RecentTyping {
        estimated_drained_at: Option<Instant>,
    }

    impl RecentTyping {
        pub fn record_events(&mut self, at: Instant, count: u32) {
            let pending = self.shortcut_delay(at);
            let allowance = (pending + TYPED_EVENT_ALLOWANCE * count).min(MAX_TYPING_ALLOWANCE);
            self.estimated_drained_at = Some(at + allowance);
        }

        pub fn shortcut_delay(&self, at: Instant) -> Duration {
            self.estimated_drained_at
                .map_or(Duration::ZERO, |end| end.saturating_duration_since(at))
        }
    }

    pub fn char_to_keysym(ch: char) -> Option<u32> {
        match ch {
            '\n' => Some(0xff0d),
            '\t' => Some(0xff09),
            c if (c as u32) < 0x20 || c as u32 == 0x7f => None,
            c if (c as u32) <= 255 => Some(c as u32),
            c => Some(0x0100_0000 | c as u32),
        }
    }

    pub fn lookup_mappable_key(
        ch: char,
        keysyms: &[u32],
        width: usize,
        min_keycode: u8,
    ) -> Option<(u8, bool)> {
        if width == 0 {
            return None;
        }
        let symbol = char_to_keysym(ch)?;
        keysyms
            .chunks_exact(width)
            .enumerate()
            .find_map(|(index, syms)| {
                syms.iter()
                    .take(2)
                    .position(|s| *s == symbol)
                    .and_then(|level| {
                        min_keycode
                            .checked_add(u8::try_from(index).ok()?)
                            .map(|code| (code, level == 1))
                    })
            })
    }

    /// Return XTest `(keycode, shifted)` strokes when every character of `text`
    /// is producible directly by levels 0/1 of the active X11 keyboard map.
    /// Returns `None` if any character is unmapped so the caller inserts the
    /// entire chunk via the X11 CLIPBOARD selection handshake instead.
    pub fn plan_keymap_typing(
        text: &str,
        keysyms: &[u32],
        width: usize,
        min_keycode: u8,
    ) -> Option<Vec<(u8, bool)>> {
        let mut strokes = Vec::with_capacity(text.len());
        for ch in text.chars() {
            strokes.push(lookup_mappable_key(ch, keysyms, width, min_keycode)?);
        }
        Some(strokes)
    }

    /// Guard single-shot CLIPBOARD payloads against exceeding `MAX_CLIPBOARD_BYTES`
    /// (so no INCR transfer is required).
    pub fn check_payload_size(bytes: &[u8]) -> Result<(), DesktopInputFailure> {
        if bytes.len() > MAX_CLIPBOARD_BYTES {
            return Err(DesktopInputFailure::TextLimitExceeded);
        }
        Ok(())
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub struct SelectionAtoms {
        pub clipboard: u32,
        pub targets: u32,
        pub utf8_string: u32,
        pub string: u32,
        pub text: u32,
        pub text_plain: u32,
        pub text_plain_utf8: u32,
        pub atom: u32,
    }

    impl SelectionAtoms {
        fn text_targets(&self) -> [u32; 5] {
            [
                self.utf8_string,
                self.string,
                self.text,
                self.text_plain,
                self.text_plain_utf8,
            ]
        }
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub struct SelectionRequestInfo {
        pub owner: u32,
        pub requestor: u32,
        pub selection: u32,
        pub target: u32,
        pub property: u32,
        pub time: u32,
    }

    #[derive(Debug, Clone, PartialEq, Eq)]
    pub enum SelectionAction {
        Ignore,
        SendTargets { property: u32, targets: Vec<u32> },
        SendText { property: u32, target_atom: u32 },
        Refuse,
    }

    pub fn handle_selection_request(
        atoms: &SelectionAtoms,
        owner_window: u32,
        request: SelectionRequestInfo,
    ) -> SelectionAction {
        if request.owner != owner_window {
            return SelectionAction::Ignore;
        }
        if request.selection != atoms.clipboard {
            return SelectionAction::Refuse;
        }
        // ICCCM 2.2: obsolete requestors may leave `property` as None (0),
        // meaning the destination property name is `target`.
        let property = if request.property == 0 {
            request.target
        } else {
            request.property
        };
        if property == 0 {
            return SelectionAction::Refuse;
        }
        if request.target == atoms.targets {
            SelectionAction::SendTargets {
                property,
                targets: std::iter::once(atoms.targets)
                    .chain(atoms.text_targets())
                    .collect(),
            }
        } else if atoms.text_targets().contains(&request.target) {
            SelectionAction::SendText {
                property,
                target_atom: request.target,
            }
        } else {
            SelectionAction::Refuse
        }
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum WaitDecision {
        Continue,
        Delivered,
        TimedOut,
    }

    /// X11 acknowledges individual conversions. Chromium can request the same
    /// selection again before committing the paste, including after a text reply.
    #[derive(Debug)]
    pub struct ClipboardWaitState {
        deadline: Instant,
        first_text_at: Option<Instant>,
        last_request_at: Instant,
        probes: HashMap<u32, u32>,
        text_requestor: Option<u32>,
        pub floor: u32,
        pub followups: u32,
    }

    impl ClipboardWaitState {
        pub fn new(started_at: Instant) -> Self {
            Self {
                deadline: started_at + CLIPBOARD_DELIVERY_TIMEOUT,
                first_text_at: None,
                last_request_at: started_at,
                probes: HashMap::new(),
                text_requestor: None,
                floor: 0,
                followups: 0,
            }
        }

        pub fn has_delivered(&self) -> bool {
            self.first_text_at.is_some()
        }

        pub fn note_request(&mut self, at: Instant) {
            self.last_request_at = at;
        }

        pub fn note_targets(&mut self, at: Instant, requestor: u32) {
            match self.text_requestor {
                None => *self.probes.entry(requestor).or_default() += 1,
                Some(id) if id == requestor => self.followups += 1,
                Some(_) => {}
            }
            self.note_request(at);
        }

        pub fn note_text_delivered(
            &mut self,
            at: Instant,
            requestor: u32,
            floors: &HashMap<u32, u32>,
        ) {
            if self.first_text_at.is_none() {
                self.first_text_at = Some(at);
                self.text_requestor = Some(requestor);
                // Plain fields make four checks. Rich editors can read text
                // again and make more checks through the same window.
                if self.probes.get(&requestor).copied().unwrap_or(0) >= 2 {
                    self.floor = floors.get(&requestor).copied().unwrap_or(CHROMIUM_FLOOR);
                }
                self.deadline = at
                    + if self.floor > 0 {
                        FOLLOWUP_MAX
                    } else {
                        CLIPBOARD_POST_DELIVERY_MAX
                    };
            }
            self.note_request(at);
        }

        pub fn learn_at_cap(&self, now: Instant, floors: &mut HashMap<u32, u32>) {
            if now >= self.deadline
                && self.followups < self.floor
                && let Some(requestor) = self.text_requestor
            {
                floors.insert(requestor, self.followups);
            }
        }

        pub fn poll_authorized(
            &self,
            now: Instant,
            queue_empty: bool,
            check_authority: impl FnOnce() -> anyhow::Result<()>,
        ) -> anyhow::Result<WaitDecision> {
            check_authority()?;
            Ok(self.poll(now, queue_empty))
        }

        pub fn poll(&self, now: Instant, queue_empty: bool) -> WaitDecision {
            if let Some(first_text_at) = self.first_text_at {
                let release_at = (first_text_at + CLIPBOARD_POST_DELIVERY_MIN)
                    .max(self.last_request_at + CLIPBOARD_POST_DELIVERY_QUIET);
                if queue_empty
                    && release_at <= now.min(self.deadline)
                    && (self.followups >= self.floor || now >= self.deadline)
                {
                    return WaitDecision::Delivered;
                }
            }
            if now >= self.deadline {
                WaitDecision::TimedOut
            } else {
                WaitDecision::Continue
            }
        }
    }

    /// Sanitize an X11 atom name for metadata-only logs: printable ASCII
    /// up to 64 bytes, replacing non-printable bytes with `?`.
    pub fn sanitize_atom_name(bytes: &[u8]) -> String {
        if bytes.is_empty() {
            return "<empty>".to_owned();
        }
        let mut out = String::with_capacity(bytes.len().min(64));
        for &b in bytes.iter().take(64) {
            if (0x20..=0x7e).contains(&b) {
                out.push(b as char);
            } else {
                out.push('?');
            }
        }
        if bytes.len() > 64 {
            out.push_str("...");
        }
        out
    }
}

#[cfg(any(target_os = "linux", test))]
pub(super) mod drag {
    use anyhow::{Context, Result, bail};
    use serde_json::Value;
    use std::time::{Duration, Instant};

    const DEFAULT_DURATION_MS: u64 = 400;
    const MIN_DURATION_MS: u64 = 380;
    const MAX_DURATION_MS: u64 = 500;
    const DEFAULT_TRAVEL_STEPS: usize = 14;
    const MIN_TRAVEL_STEPS: usize = 8;
    const MAX_TRAVEL_STEPS: usize = 32;
    // Chromium's Aura/X11 drag loop updates its cached drop acceptance from
    // renderer IPC asynchronously: arrival triggers dragenter, the first extra
    // motion triggers dragover (which calls preventDefault), and the second
    // extra motion reports the updated accepted operation via XdndStatus before
    // ButtonRelease dispatches XdndDrop. Under CPU pressure, ~13 ms steps let
    // XDragDropClient coalesce settle motions while waiting for XdndStatus, so
    // destination settle motions and the pre-release dwell keep dedicated floors.
    const TARGET_SETTLE_MOTIONS: usize = 2;
    const MIN_STEP_DELAY_MS: u64 = 12;
    const MIN_SETTLE_DELAY_MS: u64 = 60;
    const MIN_PRE_RELEASE_MS: u64 = 80;
    // Chromium Aura/X11 classifies a second ButtonPress within 500 ms and a few
    // pixels of the prior press (even across drags or page navigations) as a
    // double-click (detail=2), which enters text selection and suppresses HTML5
    // dragstart. Guard nearby same-button presses past that window in short
    // authority-checked slices before pressing.
    pub const DOUBLE_CLICK_GUARD_MS: u64 = 550;
    pub const DOUBLE_CLICK_GUARD_DISTANCE_PX: i32 = 16;
    const AUTHORITY_POLL_SLICE_MS: u64 = 25;

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub struct LastButtonPress {
        pub at: Instant,
        pub button: u8,
        pub pos: (i16, i16),
    }

    pub fn double_click_guard_delay(
        last_press: Option<LastButtonPress>,
        button: u8,
        pos: (i16, i16),
        now: Instant,
    ) -> Duration {
        let Some(prev) = last_press else {
            return Duration::ZERO;
        };
        if prev.button != button {
            return Duration::ZERO;
        }
        let dx = (i32::from(pos.0) - i32::from(prev.pos.0)).abs();
        let dy = (i32::from(pos.1) - i32::from(prev.pos.1)).abs();
        if dx > DOUBLE_CLICK_GUARD_DISTANCE_PX || dy > DOUBLE_CLICK_GUARD_DISTANCE_PX {
            return Duration::ZERO;
        }
        Duration::from_millis(DOUBLE_CLICK_GUARD_MS)
            .saturating_sub(now.saturating_duration_since(prev.at))
    }

    pub fn parse_button(args: &Value) -> Result<u8> {
        match args["button"].as_str().unwrap_or("left") {
            "left" => Ok(1),
            "middle" => Ok(2),
            "right" => Ok(3),
            _ => bail!("unsupported button"),
        }
    }

    fn parse_coordinate(args: &Value, key: &str) -> Result<i16> {
        let value = args[key]
            .as_f64()
            .filter(|n| n.is_finite())
            .with_context(|| format!("missing pointer {key}"))?;
        let rounded = value.round();
        anyhow::ensure!(
            rounded >= f64::from(i16::MIN) && rounded <= f64::from(i16::MAX),
            "pointer {key} out of range"
        );
        Ok(rounded as i16)
    }

    fn parse_u64(value: &Value) -> Option<u64> {
        value.as_u64().or_else(|| {
            value
                .as_f64()
                .filter(|n| n.is_finite() && *n >= 0.0)
                .map(|n| n.round().min(u64::MAX as f64) as u64)
        })
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub struct DragPlan {
        pub button: u8,
        pub from: (i16, i16),
        pub to: (i16, i16),
        pub travel_steps: usize,
        pub target_settle_motions: usize,
        pub pre_press_delay: Duration,
        pub step_delay: Duration,
        pub settle_delay: Duration,
        pub pre_release_delay: Duration,
    }

    impl DragPlan {
        pub fn from_args(args: &Value) -> Result<Self> {
            let button = parse_button(args)?;
            let from = (
                parse_coordinate(args, "from_x")?,
                parse_coordinate(args, "from_y")?,
            );
            let to = (
                parse_coordinate(args, "to_x")?,
                parse_coordinate(args, "to_y")?,
            );
            let travel_steps = parse_u64(&args["steps"]).map_or(DEFAULT_TRAVEL_STEPS, |n| {
                usize::try_from(n)
                    .unwrap_or(MAX_TRAVEL_STEPS)
                    .clamp(MIN_TRAVEL_STEPS, MAX_TRAVEL_STEPS)
            });
            let total_ms = parse_u64(&args["duration_ms"])
                .unwrap_or(DEFAULT_DURATION_MS)
                .clamp(MIN_DURATION_MS, MAX_DURATION_MS);
            let min_target_ms =
                TARGET_SETTLE_MOTIONS as u64 * MIN_SETTLE_DELAY_MS + MIN_PRE_RELEASE_MS;
            let travel_budget_ms = total_ms.saturating_sub(min_target_ms);
            let step_ms = (travel_budget_ms / travel_steps as u64).max(MIN_STEP_DELAY_MS);
            let settle_ms = step_ms.max(MIN_SETTLE_DELAY_MS);
            let pre_release_ms = settle_ms.max(MIN_PRE_RELEASE_MS);
            Ok(Self {
                button,
                from,
                to,
                travel_steps,
                target_settle_motions: TARGET_SETTLE_MOTIONS,
                pre_press_delay: Duration::ZERO,
                step_delay: Duration::from_millis(step_ms),
                settle_delay: Duration::from_millis(settle_ms),
                pre_release_delay: Duration::from_millis(pre_release_ms),
            })
        }

        pub fn with_double_click_guard(
            mut self,
            last_press: Option<LastButtonPress>,
            now: Instant,
        ) -> Self {
            self.pre_press_delay =
                double_click_guard_delay(last_press, self.button, self.from, now);
            self
        }

        pub fn held_motion_points(&self) -> Vec<(i16, i16)> {
            let mut points = Vec::with_capacity(self.travel_steps + self.target_settle_motions);
            let dx = f64::from(self.to.0) - f64::from(self.from.0);
            let dy = f64::from(self.to.1) - f64::from(self.from.1);
            for step in 1..=self.travel_steps {
                let t = step as f64 / self.travel_steps as f64;
                let x = (f64::from(self.from.0) + dx * t).round() as i16;
                let y = (f64::from(self.from.1) + dy * t).round() as i16;
                points.push((x, y));
            }
            for _ in 0..self.target_settle_motions {
                points.push(self.to);
            }
            points
        }
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum DragAction {
        Move(i16, i16),
        Press(u8),
        Release(u8),
        Sleep(Duration),
    }

    pub fn execute_drag(
        plan: &DragPlan,
        mut check_authority: impl FnMut() -> Result<()>,
        mut perform: impl FnMut(DragAction) -> Result<()>,
    ) -> Result<()> {
        check_authority()?;
        perform(DragAction::Move(plan.from.0, plan.from.1))?;
        let mut remaining = plan.pre_press_delay;
        while !remaining.is_zero() {
            check_authority()?;
            let slice = remaining.min(Duration::from_millis(AUTHORITY_POLL_SLICE_MS));
            perform(DragAction::Sleep(slice))?;
            remaining -= slice;
        }
        check_authority()?;
        perform(DragAction::Press(plan.button))?;
        let result = (|| -> Result<()> {
            for (index, (x, y)) in plan.held_motion_points().into_iter().enumerate() {
                let delay = if index < plan.travel_steps {
                    plan.step_delay
                } else {
                    plan.settle_delay
                };
                perform(DragAction::Sleep(delay))?;
                check_authority()?;
                perform(DragAction::Move(x, y))?;
            }
            perform(DragAction::Sleep(plan.pre_release_delay))?;
            check_authority()?;
            Ok(())
        })();
        // Release the pressed button even when takeover/stop cancels the drag
        // mid-flight, so X11 never retains a stuck pointer button.
        let release = perform(DragAction::Release(plan.button));
        result?;
        release
    }
}

#[cfg(test)]
mod tests {
    use super::drag::{
        DOUBLE_CLICK_GUARD_DISTANCE_PX, DOUBLE_CLICK_GUARD_MS, DragAction, DragPlan,
        LastButtonPress, double_click_guard_delay, execute_drag,
    };
    use super::*;
    use serde_json::json;
    use std::time::{Duration, Instant};

    fn record_drag(args: &serde_json::Value) -> Result<Vec<DragAction>> {
        let plan = DragPlan::from_args(args)?;
        let mut events = Vec::new();
        execute_drag(
            &plan,
            || Ok(()),
            |action| {
                events.push(action);
                Ok(())
            },
        )?;
        Ok(events)
    }

    fn pixels() -> Pixels {
        Pixels {
            width: 128,
            height: 128,
            screen: [128., 128.],
            rgb: Zeroizing::new(vec![0; 128 * 128 * 3]),
        }
    }
    #[test]
    fn large_displays_preserve_input_coordinates_with_bounded_frames() {
        let frame = Pixels {
            width: 2560,
            height: 1600,
            screen: [2560., 1600.],
            rgb: Zeroizing::new(vec![7; 2560 * 1600 * 3]),
        }
        .bounded();
        assert_eq!((frame.width, frame.height), (1920, 1200));
        assert_eq!(frame.screen, [2560., 1600.]);
        assert_eq!(frame.rgb.len(), 1920 * 1200 * 3);
    }
    #[test]
    fn dirty_rectangle_has_a_base_and_idle_sends_nothing() {
        let mut encoder = Encoder::new();
        let first = encoder.encode(pixels(), 0, false).unwrap().unwrap().0;
        assert_eq!(&first[..4], b"NYXD");
        assert_eq!(u64::from_be_bytes(first[16..24].try_into().unwrap()), 0);
        assert!(encoder.encode(pixels(), 1, false).unwrap().is_none());
        let mut changed = pixels();
        changed.rgb[127 * 128 * 3 + 127 * 3] = 255;
        let delta = encoder.encode(changed, 8, false).unwrap().unwrap().0;
        assert_eq!(u64::from_be_bytes(delta[16..24].try_into().unwrap()), 8);
        assert_eq!(u16::from_be_bytes(delta[8..10].try_into().unwrap()), 64);
        assert_eq!(u16::from_be_bytes(delta[12..14].try_into().unwrap()), 64);
        assert!(encoder.encode(pixels(), 9, true).unwrap().is_some());
    }

    #[test]
    fn drag_sequence_interpolates_held_motions_and_settles_on_target_before_release() {
        let events = record_drag(&json!({
            "from_x": 206.4,
            "from_y": 123.2,
            "to_x": 603.6,
            "to_y": 189.4,
            "button": "left",
            "duration_ms": 420,
            "count": 3
        }))
        .unwrap();

        assert_eq!(events[0], DragAction::Move(206, 123));
        assert_eq!(events[1], DragAction::Press(1));
        assert_eq!(events.last().copied(), Some(DragAction::Release(1)));

        let presses = events
            .iter()
            .filter(|e| matches!(e, DragAction::Press(_)))
            .count();
        let releases = events
            .iter()
            .filter(|e| matches!(e, DragAction::Release(_)))
            .count();
        assert_eq!(
            (presses, releases),
            (1, 1),
            "drag must press and release once"
        );

        let held = &events[2..events.len() - 1];
        let moves: Vec<(i16, i16)> = held
            .iter()
            .filter_map(|e| match *e {
                DragAction::Move(x, y) => Some((x, y)),
                _ => None,
            })
            .collect();
        assert!(
            moves.len() >= 16,
            "expected interpolated travel plus target settle motions, got {moves:?}"
        );
        assert_ne!(
            moves[0],
            (604, 189),
            "first held motion must not teleport directly to the destination"
        );
        assert!(
            moves
                .windows(2)
                .all(|pair| pair[0].0 <= pair[1].0 && pair[0].1 <= pair[1].1),
            "held motions must advance monotonically toward the target: {moves:?}"
        );
        // The last three held motions land on the target so Chromium processes
        // dragenter -> dragover -> XdndStatus even on a narrow dragover-only drop zone.
        assert_eq!(
            &moves[moves.len() - 3..],
            &[(604, 189), (604, 189), (604, 189)]
        );

        let total_sleep: Duration = held
            .iter()
            .filter_map(|e| match *e {
                DragAction::Sleep(d) => Some(d),
                _ => None,
            })
            .sum();
        assert!(
            total_sleep >= Duration::from_millis(360) && total_sleep <= Duration::from_millis(520),
            "drag pacing {total_sleep:?} must be within Chromium/responsiveness bounds"
        );
        // The two target settle motions and pre-release dwell each get
        // dedicated floors so Chromium completes dragenter -> dragover ->
        // XdndStatus even under CPU contention.
        let sleeps: Vec<Duration> = held
            .iter()
            .filter_map(|e| match *e {
                DragAction::Sleep(d) => Some(d),
                _ => None,
            })
            .collect();
        assert!(
            sleeps[sleeps.len() - 3] >= Duration::from_millis(60)
                && sleeps[sleeps.len() - 2] >= Duration::from_millis(60),
            "expected >=60ms settle sleeps before target settle motions, got {sleeps:?}"
        );
        assert!(
            matches!(held.last(), Some(DragAction::Sleep(d)) if *d >= Duration::from_millis(80)),
            "expected >=80ms pre-release settle pause before ButtonRelease, got {:?}",
            held.last()
        );
    }

    #[test]
    fn drag_duration_clamps_fast_flicks_and_long_holds_and_validates_inputs() {
        for fast in [
            json!({"from_x": 10, "from_y": 20, "to_x": 210, "to_y": 120, "duration_ms": 0}),
            json!({"from_x": 10, "from_y": 20, "to_x": 210, "to_y": 120}),
        ] {
            let plan = DragPlan::from_args(&fast).unwrap();
            assert!(plan.step_delay >= Duration::from_millis(12));
            assert!(plan.settle_delay >= Duration::from_millis(60));
            assert!(plan.pre_release_delay >= Duration::from_millis(80));
            let events = record_drag(&fast).unwrap();
            let total_sleep: Duration = events
                .iter()
                .filter_map(|e| match *e {
                    DragAction::Sleep(d) => Some(d),
                    _ => None,
                })
                .sum();
            assert!(
                total_sleep >= Duration::from_millis(360)
                    && total_sleep <= Duration::from_millis(520),
                "{total_sleep:?}"
            );
        }

        let slow = json!({
            "from_x": 10,
            "from_y": 20,
            "to_x": 210,
            "to_y": 120,
            "button": "right",
            "duration_ms": 10_000
        });
        let events = record_drag(&slow).unwrap();
        assert_eq!(events[1], DragAction::Press(3));
        assert_eq!(events.last().copied(), Some(DragAction::Release(3)));
        let total_sleep: Duration = events
            .iter()
            .filter_map(|e| match *e {
                DragAction::Sleep(d) => Some(d),
                _ => None,
            })
            .sum();
        assert!(total_sleep <= Duration::from_millis(520), "{total_sleep:?}");

        let zero_distance = record_drag(&json!({
            "from_x": 50,
            "from_y": 60,
            "to_x": 50,
            "to_y": 60,
            "button": "middle"
        }))
        .unwrap();
        assert_eq!(zero_distance[0], DragAction::Move(50, 60));
        assert_eq!(zero_distance[1], DragAction::Press(2));
        assert_eq!(zero_distance.last().copied(), Some(DragAction::Release(2)));

        assert!(DragPlan::from_args(&json!({"from_x": 1, "from_y": 2, "to_x": 3})).is_err());
        assert!(
            DragPlan::from_args(&json!({
                "from_x": 1,
                "from_y": 2,
                "to_x": 3,
                "to_y": 4,
                "button": "side"
            }))
            .is_err()
        );
    }

    #[test]
    fn drag_cancellation_releases_held_button_without_completing_drop() {
        let plan = DragPlan::from_args(&json!({
            "from_x": 100,
            "from_y": 100,
            "to_x": 500,
            "to_y": 200
        }))
        .unwrap();

        // Cancel before press: no press and no stray release.
        let mut before_press = Vec::new();
        let err = execute_drag(
            &plan,
            || anyhow::bail!("desktop controller changed"),
            |action| {
                before_press.push(action);
                Ok(())
            },
        )
        .unwrap_err();
        assert!(err.to_string().contains("desktop controller changed"));
        assert!(before_press.is_empty());

        // Cancel mid-drag after press + 3 held moves: stop moving toward target,
        // still emit ButtonRelease so X11 never retains a stuck button.
        let mut mid_drag = Vec::new();
        let mut checks = 0usize;
        let err = execute_drag(
            &plan,
            || {
                checks += 1;
                if checks > 5 {
                    anyhow::bail!("desktop controller changed");
                }
                Ok(())
            },
            |action| {
                mid_drag.push(action);
                Ok(())
            },
        )
        .unwrap_err();
        assert!(err.to_string().contains("desktop controller changed"));
        assert_eq!(mid_drag[0], DragAction::Move(100, 100));
        assert_eq!(mid_drag[1], DragAction::Press(1));
        assert_eq!(mid_drag.last().copied(), Some(DragAction::Release(1)));
        assert!(
            !mid_drag.contains(&DragAction::Move(500, 200)),
            "cancelled drag must not continue to destination: {mid_drag:?}"
        );

        // Cancel after initial Move(from) but before ButtonPress: no Press, no stray Release.
        let mut after_initial_move = Vec::new();
        let mut checks = 0usize;
        let err = execute_drag(
            &plan,
            || {
                checks += 1;
                if checks > 1 {
                    anyhow::bail!("desktop controller changed");
                }
                Ok(())
            },
            |action| {
                after_initial_move.push(action);
                Ok(())
            },
        )
        .unwrap_err();
        assert!(err.to_string().contains("desktop controller changed"));
        assert_eq!(after_initial_move, vec![DragAction::Move(100, 100)]);

        // Cancel during pre-release dwell: still releases held button and returns error.
        let mut pre_release = Vec::new();
        let mut checks = 0usize;
        let total_checks_before_release = 2 + plan.held_motion_points().len();
        let err = execute_drag(
            &plan,
            || {
                checks += 1;
                if checks > total_checks_before_release {
                    anyhow::bail!("desktop controller changed");
                }
                Ok(())
            },
            |action| {
                pre_release.push(action);
                Ok(())
            },
        )
        .unwrap_err();
        assert!(err.to_string().contains("desktop controller changed"));
        assert_eq!(pre_release.last().copied(), Some(DragAction::Release(1)));
    }

    #[test]
    fn double_click_guard_waits_only_for_recent_nearby_same_button_press() {
        let t0 = Instant::now();
        let prev = LastButtonPress {
            at: t0,
            button: 1,
            pos: (193, 280),
        };
        assert_eq!(
            double_click_guard_delay(None, 1, (193, 280), t0),
            Duration::ZERO
        );
        // Back-to-back press at the same point after 470 ms waits the remaining 80 ms.
        assert_eq!(
            double_click_guard_delay(Some(prev), 1, (193, 280), t0 + Duration::from_millis(470)),
            Duration::from_millis(DOUBLE_CLICK_GUARD_MS - 470)
        );
        // Within spatial guard radius on both axes still guards.
        assert_eq!(
            double_click_guard_delay(
                Some(prev),
                1,
                (
                    193 + DOUBLE_CLICK_GUARD_DISTANCE_PX as i16,
                    280 - DOUBLE_CLICK_GUARD_DISTANCE_PX as i16,
                ),
                t0 + Duration::from_millis(100),
            ),
            Duration::from_millis(DOUBLE_CLICK_GUARD_MS - 100)
        );
        // Outside spatial guard radius, different button, or past window pays zero delay.
        assert_eq!(
            double_click_guard_delay(
                Some(prev),
                1,
                (193 + DOUBLE_CLICK_GUARD_DISTANCE_PX as i16 + 1, 280),
                t0 + Duration::from_millis(100),
            ),
            Duration::ZERO
        );
        assert_eq!(
            double_click_guard_delay(Some(prev), 3, (193, 280), t0 + Duration::from_millis(100)),
            Duration::ZERO
        );
        assert_eq!(
            double_click_guard_delay(
                Some(prev),
                1,
                (193, 280),
                t0 + Duration::from_millis(DOUBLE_CLICK_GUARD_MS),
            ),
            Duration::ZERO
        );
        // Extreme i16 coordinates must not overflow distance arithmetic.
        let far = LastButtonPress {
            at: t0,
            button: 1,
            pos: (i16::MIN, i16::MIN),
        };
        assert_eq!(
            double_click_guard_delay(
                Some(far),
                1,
                (i16::MAX, i16::MAX),
                t0 + Duration::from_millis(10),
            ),
            Duration::ZERO
        );
    }

    #[test]
    fn drag_pre_press_guard_sleeps_in_authority_checked_slices_before_press() {
        let t0 = Instant::now();
        let prev = LastButtonPress {
            at: t0,
            button: 1,
            pos: (193, 280),
        };
        let plan = DragPlan::from_args(&json!({
            "from_x": 193,
            "from_y": 280,
            "to_x": 403,
            "to_y": 298,
            "button": "left",
            "duration_ms": 0
        }))
        .unwrap()
        .with_double_click_guard(Some(prev), t0 + Duration::from_millis(485));
        assert_eq!(plan.pre_press_delay, Duration::from_millis(65));

        let mut events = Vec::new();
        execute_drag(
            &plan,
            || Ok(()),
            |action| {
                events.push(action);
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(events[0], DragAction::Move(193, 280));
        assert_eq!(
            &events[1..5],
            &[
                DragAction::Sleep(Duration::from_millis(25)),
                DragAction::Sleep(Duration::from_millis(25)),
                DragAction::Sleep(Duration::from_millis(15)),
                DragAction::Press(1),
            ]
        );
        assert_eq!(events.last().copied(), Some(DragAction::Release(1)));

        // Losing authority during pre-press guard aborts before pressing with no stray release.
        let mut aborted = Vec::new();
        let mut checks = 0usize;
        let err = execute_drag(
            &plan,
            || {
                checks += 1;
                if checks > 2 {
                    anyhow::bail!("desktop controller changed");
                }
                Ok(())
            },
            |action| {
                aborted.push(action);
                Ok(())
            },
        )
        .unwrap_err();
        assert!(err.to_string().contains("desktop controller changed"));
        assert_eq!(
            aborted,
            vec![
                DragAction::Move(193, 280),
                DragAction::Sleep(Duration::from_millis(25)),
            ]
        );
    }

    #[test]
    fn click_count_preserves_single_and_multi_click_semantics() {
        use super::input::{CLICK_COUNT_MAX, CLICK_COUNT_MIN, parse_click_count};
        assert_eq!(parse_click_count(&json!({})), CLICK_COUNT_MIN);
        assert_eq!(parse_click_count(&json!({"count": null})), CLICK_COUNT_MIN);
        assert_eq!(parse_click_count(&json!({"count": 0})), CLICK_COUNT_MIN);
        assert_eq!(parse_click_count(&json!({"count": 1})), 1);
        assert_eq!(parse_click_count(&json!({"count": 2})), 2);
        assert_eq!(parse_click_count(&json!({"count": 3})), 3);
        assert_eq!(parse_click_count(&json!({"count": 4})), CLICK_COUNT_MAX);
        assert_eq!(parse_click_count(&json!({"count": 99})), CLICK_COUNT_MAX);
    }

    #[test]
    fn post_hotkey_settle_guards_immediate_keyboard_input_without_delaying_normal_typing() {
        use super::input::{
            POST_HOTKEY_SETTLE_MS, clears_post_hotkey_settle, post_hotkey_settle_delay,
        };
        let t0 = Instant::now();
        // No prior hotkey: zero delay for every tool.
        for tool in [
            "type_text",
            "press_key",
            "hotkey",
            "click",
            "drag",
            "move_cursor",
            "scroll",
        ] {
            assert_eq!(post_hotkey_settle_delay(None, tool, t0), Duration::ZERO);
        }
        // Immediately after a hotkey: keyboard tools wait the bounded settle window.
        for tool in ["type_text", "press_key", "hotkey"] {
            assert_eq!(
                post_hotkey_settle_delay(Some(t0), tool, t0),
                Duration::from_millis(POST_HOTKEY_SETTLE_MS)
            );
            assert_eq!(
                post_hotkey_settle_delay(Some(t0), tool, t0 + Duration::from_millis(30)),
                Duration::from_millis(POST_HOTKEY_SETTLE_MS - 30)
            );
            assert_eq!(
                post_hotkey_settle_delay(
                    Some(t0),
                    tool,
                    t0 + Duration::from_millis(POST_HOTKEY_SETTLE_MS),
                ),
                Duration::ZERO
            );
            assert_eq!(
                post_hotkey_settle_delay(Some(t0), tool, t0 + Duration::from_millis(130)),
                Duration::ZERO
            );
        }
        // Pointer/scroll tools never wait on a prior hotkey; incidental cursor motion
        // or scroll does not clear a pending settle before the first typed character.
        for tool in ["move_cursor", "scroll", "click", "drag"] {
            assert_eq!(post_hotkey_settle_delay(Some(t0), tool, t0), Duration::ZERO);
        }
        assert!(!clears_post_hotkey_settle("move_cursor"));
        assert!(!clears_post_hotkey_settle("scroll"));
        for tool in ["type_text", "press_key", "hotkey", "click", "drag"] {
            assert!(clears_post_hotkey_settle(tool));
        }
    }

    #[test]
    fn post_hotkey_settle_sleeps_in_authority_checked_slices_and_aborts_on_control_change() {
        use super::input::{POST_HOTKEY_SETTLE_MS, wait_post_hotkey_settle};
        let mut sleeps = Vec::new();
        let mut checks = 0usize;
        wait_post_hotkey_settle(
            Duration::from_millis(POST_HOTKEY_SETTLE_MS),
            || {
                checks += 1;
                Ok(())
            },
            |slice| {
                sleeps.push(slice);
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(
            sleeps,
            vec![
                Duration::from_millis(25),
                Duration::from_millis(25),
                Duration::from_millis(25),
                Duration::from_millis(5),
            ]
        );
        assert_eq!(checks, 5);

        // Zero delay skips sleeping and extra authority polls.
        let mut zero_sleeps = Vec::new();
        let mut zero_checks = 0usize;
        wait_post_hotkey_settle(
            Duration::ZERO,
            || {
                zero_checks += 1;
                Ok(())
            },
            |slice| {
                zero_sleeps.push(slice);
                Ok(())
            },
        )
        .unwrap();
        assert!(zero_sleeps.is_empty());
        assert_eq!(zero_checks, 0);

        // Losing controller authority mid-settle aborts before injecting the keystroke.
        let mut aborted_sleeps = Vec::new();
        let mut abort_checks = 0usize;
        let err = wait_post_hotkey_settle(
            Duration::from_millis(POST_HOTKEY_SETTLE_MS),
            || {
                abort_checks += 1;
                if abort_checks > 2 {
                    anyhow::bail!("desktop controller changed");
                }
                Ok(())
            },
            |slice| {
                aborted_sleeps.push(slice);
                Ok(())
            },
        )
        .unwrap_err();
        assert!(err.to_string().contains("desktop controller changed"));
        assert_eq!(
            aborted_sleeps,
            vec![Duration::from_millis(25), Duration::from_millis(25)]
        );
    }

    #[test]
    fn keymap_typing_accepts_all_mappable_chunks_and_defers_unmapped_to_clipboard() {
        use super::clipboard::plan_keymap_typing;

        // Minimal 2-level keyboard map starting at min_keycode = 8:
        // keycode 8: 'a' / 'A'
        // keycode 9: 'b' / 'B'
        // keycode 10: ' ' / ' '
        // keycode 11: Return (0xff0d) / Return
        // keycode 12: Tab (0xff09) / Tab
        let keysyms = vec![
            b'a' as u32,
            b'A' as u32,
            b'b' as u32,
            b'B' as u32,
            b' ' as u32,
            b' ' as u32,
            0xff0d,
            0xff0d,
            0xff09,
            0xff09,
        ];

        assert_eq!(plan_keymap_typing("", &keysyms, 2, 8), Some(vec![]));
        assert_eq!(
            plan_keymap_typing("aB \n\t", &keysyms, 2, 8),
            Some(vec![
                (8, false),
                (9, true),
                (10, false),
                (11, false),
                (12, false),
            ])
        );
        // Any non-ASCII, accented, unmapped ASCII, or control char sends the whole chunk to clipboard.
        assert_eq!(plan_keymap_typing("ab交接", &keysyms, 2, 8), None);
        assert_eq!(plan_keymap_typing("é", &keysyms, 2, 8), None);
        assert_eq!(plan_keymap_typing("ab\r", &keysyms, 2, 8), None);
        assert_eq!(plan_keymap_typing("abc", &keysyms, 2, 8), None);
        assert_eq!(plan_keymap_typing("a", &keysyms, 0, 8), None);
    }

    #[test]
    fn clipboard_selection_request_handles_targets_text_refusal_and_size_guard() {
        use super::super::desktop::DesktopInputFailure;
        use super::clipboard::{
            MAX_CLIPBOARD_BYTES, SelectionAction, SelectionAtoms, SelectionRequestInfo,
            check_payload_size, handle_selection_request,
        };

        let atoms = SelectionAtoms {
            clipboard: 100,
            targets: 101,
            utf8_string: 102,
            string: 103,
            text: 104,
            text_plain: 105,
            text_plain_utf8: 106,
            atom: 4,
        };
        let req = |owner: u32, selection: u32, target: u32, property: u32| SelectionRequestInfo {
            owner,
            requestor: 999,
            selection,
            target,
            property,
            time: 42,
        };

        // TARGETS returns all advertised target atoms.
        assert_eq!(
            handle_selection_request(&atoms, 50, req(50, atoms.clipboard, atoms.targets, 200)),
            SelectionAction::SendTargets {
                property: 200,
                targets: vec![
                    atoms.targets,
                    atoms.utf8_string,
                    atoms.string,
                    atoms.text,
                    atoms.text_plain,
                    atoms.text_plain_utf8
                ],
            }
        );

        // Each text conversion writes the chunk bytes with the requested type.
        for target in [
            atoms.utf8_string,
            atoms.string,
            atoms.text,
            atoms.text_plain,
            atoms.text_plain_utf8,
        ] {
            assert_eq!(
                handle_selection_request(&atoms, 50, req(50, atoms.clipboard, target, 201)),
                SelectionAction::SendText {
                    property: 201,
                    target_atom: target,
                }
            );
        }

        // Legacy ICCCM request with property == 0 writes to property named by target.
        assert_eq!(
            handle_selection_request(&atoms, 50, req(50, atoms.clipboard, atoms.utf8_string, 0)),
            SelectionAction::SendText {
                property: atoms.utf8_string,
                target_atom: atoms.utf8_string,
            }
        );

        // Unsupported target or wrong selection is refused (SelectionNotify with property None).
        assert_eq!(
            handle_selection_request(&atoms, 50, req(50, atoms.clipboard, 777, 202)),
            SelectionAction::Refuse
        );
        assert_eq!(
            handle_selection_request(&atoms, 50, req(50, 888, atoms.utf8_string, 202)),
            SelectionAction::Refuse
        );

        // Request for another owner window is ignored.
        assert_eq!(
            handle_selection_request(&atoms, 50, req(51, atoms.clipboard, atoms.utf8_string, 202)),
            SelectionAction::Ignore
        );

        // Size guard accepts up to MAX_CLIPBOARD_BYTES (8,192) and refuses larger payloads.
        assert_eq!(check_payload_size(&vec![b'x'; MAX_CLIPBOARD_BYTES]), Ok(()));
        assert_eq!(
            check_payload_size(&vec![b'x'; MAX_CLIPBOARD_BYTES + 1]),
            Err(DesktopInputFailure::TextLimitExceeded)
        );
    }

    #[test]
    fn clipboard_after_large_typed_chunk_accepts_a_late_read_within_the_cap() {
        use super::clipboard::{ClipboardWaitState, RecentTyping, WaitDecision};

        let start = Instant::now();
        let mut typing = RecentTyping::default();
        for _ in 0..8_190 {
            typing.record_events(start, 4);
        }
        let shortcut_at = start + typing.shortcut_delay(start);
        assert_eq!(shortcut_at, start + Duration::from_secs(10));
        let mut wait = ClipboardWaitState::new(shortcut_at);
        assert_eq!(wait.poll(shortcut_at, true), WaitDecision::Continue);
        let last_chance = start + Duration::from_secs(20) - Duration::from_millis(1);
        assert_eq!(wait.poll(last_chance, false), WaitDecision::Continue);
        assert_eq!(
            wait.poll(start + Duration::from_secs(20), true),
            WaitDecision::TimedOut
        );

        wait.note_text_delivered(last_chance, 1, &Default::default());
        assert_eq!(
            wait.poll(last_chance + Duration::from_millis(999), true),
            WaitDecision::Continue
        );
        assert_eq!(
            wait.poll(last_chance + Duration::from_secs(1), true),
            WaitDecision::Delivered
        );
    }

    #[test]
    fn clipboard_unfocused_timeout_accounts_only_for_recent_typing() {
        use super::clipboard::{ClipboardWaitState, RecentTyping, WaitDecision};

        let start = Instant::now();
        let mut typing = RecentTyping::default();
        let timeout = |at, typing: &RecentTyping, duration| {
            let wait = ClipboardWaitState::new(at + typing.shortcut_delay(at));
            assert_eq!(
                wait.poll(at + duration - Duration::from_millis(1), true),
                WaitDecision::Continue
            );
            assert_eq!(wait.poll(at + duration, true), WaitDecision::TimedOut);
        };
        timeout(start, &typing, Duration::from_secs(10));
        typing.record_events(start, 1_000);
        let later = start + Duration::from_millis(300);
        typing.record_events(later, 500);
        timeout(later, &typing, Duration::from_millis(10_600));
        timeout(
            later + Duration::from_millis(600),
            &typing,
            Duration::from_secs(10),
        );
    }

    #[test]
    fn clipboard_floor_is_scoped_to_first_text_requestor() {
        use super::clipboard::{ClipboardWaitState, WaitDecision};
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        for probes in 0..=2 {
            let mut wait = ClipboardWaitState::new(start);
            wait.note_targets(start, 9);
            wait.note_targets(start, 9);
            for _ in 0..probes {
                wait.note_targets(start, 7);
            }
            wait.note_text_delivered(start, 7, &Default::default());
            wait.note_targets(at(10), 9);
            wait.note_text_delivered(at(20), 9, &Default::default());
            wait.note_targets(at(30), 9);
            assert_eq!(wait.followups, 0);
            if probes < 2 {
                assert_eq!(wait.floor, 0);
                assert_eq!(wait.poll(at(1000), true), WaitDecision::Delivered);
                continue;
            }
            assert_eq!(wait.floor, 4);
            for n in 0..4 {
                assert_eq!(wait.poll(at(1000 + n * 500), true), WaitDecision::Continue);
                wait.note_targets(at(1000 + n * 500), 7);
            }
            assert_eq!(wait.poll(at(2999), true), WaitDecision::Continue);
            assert_eq!(wait.poll(at(3000), false), WaitDecision::Continue);
            assert_eq!(wait.poll(at(3000), true), WaitDecision::Delivered);
        }
    }

    #[test]
    fn clipboard_cap_only_lowers_the_matching_windows_floor() {
        use super::clipboard::{ClipboardWaitState, WaitDecision};
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let mut floors = std::collections::HashMap::new();
        for (window, expected, replies) in [
            (7, 4, 3),
            (7, 3, 10),
            (7, 3, 0),
            (7, 0, 4),
            (7, 0, 0),
            (9, 4, 4),
        ] {
            let mut wait = ClipboardWaitState::new(start);
            wait.note_targets(start, window);
            wait.note_targets(start, window);
            wait.note_text_delivered(start, window, &floors);
            assert_eq!(wait.floor, expected);
            for _ in 0..replies {
                wait.note_targets(at(50), window);
            }
            if replies < expected {
                assert_eq!(wait.poll(at(4999), true), WaitDecision::Continue);
                wait.learn_at_cap(at(4999), &mut floors);
                assert_eq!(floors.get(&window).copied().unwrap_or(4), expected);
                assert_eq!(wait.poll(at(5000), true), WaitDecision::Delivered);
                wait.learn_at_cap(at(5000), &mut floors);
                assert_eq!(floors[&window], replies);
            } else {
                assert_eq!(wait.poll(at(999), true), WaitDecision::Continue);
                assert_eq!(wait.poll(at(1000), true), WaitDecision::Delivered);
                wait.learn_at_cap(at(5000), &mut floors);
                if expected == 0 {
                    wait.note_request(at(1900));
                    assert_eq!(wait.poll(at(2000), true), WaitDecision::TimedOut);
                }
            }
        }
    }

    #[test]
    fn clipboard_control_change_interrupts_missing_followups() {
        use super::clipboard::{ClipboardWaitState, WaitDecision};
        let start = Instant::now();
        let mut wait = ClipboardWaitState::new(start);
        wait.note_targets(start, 7);
        wait.note_targets(start, 7);
        wait.note_text_delivered(start, 7, &Default::default());
        let (tx, rx) = tokio::sync::watch::channel(1u64);
        let check = || {
            anyhow::ensure!(*rx.borrow() == 1, "desktop controller changed");
            Ok(())
        };
        let now = start + Duration::from_secs(2);
        assert_eq!(
            wait.poll_authorized(now, true, check).unwrap(),
            WaitDecision::Continue
        );
        tx.send_replace(2);
        assert!(wait.poll_authorized(now, true, check).is_err());
        assert!(wait.poll_authorized(now, false, check).is_err());
    }

    #[test]
    fn clipboard_stays_owned_while_chromium_inserts_after_a_single_text_read() {
        use super::clipboard::{ClipboardWaitState, WaitDecision};

        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let mut wait = ClipboardWaitState::new(start);
        wait.note_text_delivered(at(208), 1, &Default::default());
        for ms in [213, 218, 223] {
            wait.note_request(at(ms));
        }
        // The renderer can still be inside the paste handler after 500 ms of silence.
        assert_eq!(wait.poll(at(725), true), WaitDecision::Continue);
        assert_eq!(wait.poll(at(1207), true), WaitDecision::Continue);
        assert_eq!(wait.poll(at(1208), true), WaitDecision::Delivered);
    }

    #[test]
    fn clipboard_follow_up_text_restarts_only_the_quiet_period() {
        use super::clipboard::{ClipboardWaitState, WaitDecision};

        let start = Instant::now();
        let mut wait = ClipboardWaitState::new(start);
        wait.note_text_delivered(start, 1, &Default::default());
        wait.note_text_delivered(start + Duration::from_millis(800), 1, &Default::default());
        assert_eq!(
            wait.poll(start + Duration::from_millis(1299), true),
            WaitDecision::Continue
        );
        assert_eq!(
            wait.poll(start + Duration::from_millis(1300), true),
            WaitDecision::Delivered
        );
    }

    #[test]
    fn clipboard_wait_state_serves_trailing_targets_and_bounds_quiescence() {
        use super::clipboard::{
            CLIPBOARD_DELIVERY_TIMEOUT, CLIPBOARD_POST_DELIVERY_MAX, CLIPBOARD_POST_DELIVERY_QUIET,
            ClipboardWaitState, WaitDecision, sanitize_atom_name,
        };

        let t0 = Instant::now();
        let mut wait = ClipboardWaitState::new(t0);
        assert!(!wait.has_delivered());
        assert_eq!(wait.poll(t0, true), WaitDecision::Continue);

        // Non-text TARGETS probes never mark delivery; deadline still expires.
        wait.note_request(t0 + Duration::from_millis(50));
        assert!(!wait.has_delivered());
        assert_eq!(
            wait.poll(
                t0 + CLIPBOARD_DELIVERY_TIMEOUT - Duration::from_millis(1),
                true
            ),
            WaitDecision::Continue
        );
        assert_eq!(
            wait.poll(t0 + CLIPBOARD_DELIVERY_TIMEOUT, true),
            WaitDecision::TimedOut
        );

        // Once text is delivered, stay alive through trailing TARGETS probes and
        // complete once CLIPBOARD_POST_DELIVERY_QUIET elapses with no new request.
        let mut delivered = ClipboardWaitState::new(t0);
        let t_text = t0 + Duration::from_millis(1_800);
        delivered.note_text_delivered(t_text, 1, &Default::default());
        assert!(delivered.has_delivered());
        assert_eq!(delivered.poll(t_text, true), WaitDecision::Continue);
        let t_trailing = t_text + Duration::from_millis(885);
        assert_eq!(delivered.poll(t_trailing, true), WaitDecision::Continue);
        delivered.note_request(t_trailing);
        assert_eq!(
            delivered.poll(
                t_trailing + CLIPBOARD_POST_DELIVERY_QUIET - Duration::from_millis(1),
                true
            ),
            WaitDecision::Continue
        );
        assert_eq!(
            delivered.poll(t_trailing + CLIPBOARD_POST_DELIVERY_QUIET, false),
            WaitDecision::Continue
        );
        assert_eq!(
            delivered.poll(t_trailing + CLIPBOARD_POST_DELIVERY_QUIET, true),
            WaitDecision::Delivered
        );

        // Continuous trailing requests cannot extend post-delivery settle past the cap.
        let mut capped = ClipboardWaitState::new(t0);
        capped.note_text_delivered(t_text, 1, &Default::default());
        let t_near_cap = t_text + CLIPBOARD_POST_DELIVERY_MAX - Duration::from_millis(10);
        capped.note_text_delivered(t_near_cap, 1, &Default::default());
        assert_eq!(capped.poll(t_near_cap, false), WaitDecision::Continue);
        assert_eq!(
            capped.poll(t_text + CLIPBOARD_POST_DELIVERY_MAX, true),
            WaitDecision::TimedOut
        );

        // Atom name sanitization keeps printable ASCII and bounds length.
        assert_eq!(sanitize_atom_name(b"text/html"), "text/html");
        assert_eq!(sanitize_atom_name(b""), "<empty>");
        assert_eq!(sanitize_atom_name(b"BAD\n\x00\xffATOM"), "BAD???ATOM");
        assert_eq!(
            sanitize_atom_name(&[b'A'; 70]),
            format!("{}...", "A".repeat(64))
        );
    }
}
