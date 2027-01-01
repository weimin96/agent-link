//! One-shot, memory-only frame authority. Driver tokens and geometry never
//! cross into remote arguments. A new native capture must reproduce the exact
//! admitted pixels + scope before any relative input.
use super::SelectedWindow;
use agentlink_domain::{DomainError, ErrorCode, RequestId};
use agentlink_protocol::{ComputerDirection, ComputerFrame, ComputerKey, ComputerOperation};
use base64::{engine::general_purpose::STANDARD, Engine};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    io::Cursor,
    time::{Duration, Instant},
};
pub(in crate::plugins) const STALE: &str = "窗口画面已变化，需重新观察";
const BAD: &str = "所选窗口画面无法安全核验";
pub(super) fn denied() -> DomainError {
    DomainError::new(ErrorCode::PermissionDenied, BAD)
}
#[cfg(any(
    all(target_os = "macos", target_arch = "aarch64"),
    all(target_os = "windows", target_arch = "x86_64")
))]
pub(in crate::plugins) const MAX_REPLY: u64 = 12 * 1024 * 1024;
const LIMIT: u16 = 900;
const MAC_TREE_LIMIT: usize = 512;
const WINDOWS_TREE_LIMIT: usize = 200;
#[derive(Clone)]
pub(in crate::plugins) struct Capture {
    pub picture: ComputerFrame,
    stamp: [u8; 32],
    capture_id: String,
    revision: u64,
    width: u16,
    height: u16,
    expiry: Instant,
    #[cfg(any(windows, test))]
    native_bounds: Option<PhysicalBounds>,
}
// Coordinates are produced exclusively from a newly verified driver's exact
// native crop, never accepted from a peer as screen coordinates. Non-integral
// or ambiguous geometry means the UIA route is not eligible.
#[cfg(any(windows, test))]
#[derive(Clone, Copy)]
struct PhysicalBounds {
    x: i32,
    y: i32,
    width: u32,
    height: u32,
}
#[cfg(any(windows, test))]
impl PhysicalBounds {
    fn from_driver(v: &Value) -> Option<Self> {
        let x = i32::try_from(v["x"].as_i64()?).ok()?;
        let y = i32::try_from(v["y"].as_i64()?).ok()?;
        let width = u32::try_from(v["width"].as_u64()?)
            .ok()
            .filter(|n| (1..32768).contains(n))?;
        let height = u32::try_from(v["height"].as_u64()?)
            .ok()
            .filter(|n| (1..32768).contains(n))?;
        Some(Self {
            x,
            y,
            width,
            height,
        })
    }
    fn point(self, x: u16, y: u16, preview_width: u16, preview_height: u16) -> Option<(i32, i32)> {
        if x >= preview_width || y >= preview_height {
            return None;
        }
        let sx = self.x.checked_add(
            i32::try_from(u64::from(x) * u64::from(self.width) / u64::from(preview_width)).ok()?,
        )?;
        let sy = self.y.checked_add(
            i32::try_from(u64::from(y) * u64::from(self.height) / u64::from(preview_height))
                .ok()?,
        )?;
        Some((sx, sy))
    }
}
#[derive(Default)]
pub(super) struct Slot {
    frame: Option<Capture>,
    shared: bool,
}
impl Slot {
    pub fn clear(&mut self) {
        self.frame = None;
        self.shared = false;
    }
    pub fn captured(&mut self, c: Capture) -> ComputerFrame {
        self.clear();
        let p = c.picture.clone();
        self.frame = Some(c);
        p
    }
    pub fn share(&mut self, id: RequestId) -> Result<(), DomainError> {
        if !self
            .frame
            .as_ref()
            .is_some_and(|f| f.picture.frame_id == id && Instant::now() < f.expiry)
        {
            return Err(denied());
        }
        self.shared = true;
        Ok(())
    }
    pub fn preview(&self, op: &ComputerOperation) -> Result<ComputerFrame, DomainError> {
        self.get(op).map(|c| c.picture.clone())
    }
    fn get(&self, op: &ComputerOperation) -> Result<&Capture, DomainError> {
        self.frame
            .as_ref()
            .filter(|f| self.shared && op.inside(&f.picture) && Instant::now() < f.expiry)
            .ok_or_else(denied)
    }
    pub fn take(&mut self, op: &ComputerOperation) -> Result<Job, DomainError> {
        if matches!(op, ComputerOperation::Snapshot) {
            self.clear();
            return Ok(Job::Capture);
        }
        let frame = self.get(op)?.clone();
        self.clear();
        Ok(Job::Action {
            op: op.clone(),
            frame: Box::new(frame),
        })
    }
}
pub(in crate::plugins) enum Job {
    Capture,
    Action {
        op: ComputerOperation,
        frame: Box<Capture>,
    },
}
#[cfg(any(
    all(target_os = "macos", target_arch = "aarch64"),
    all(target_os = "windows", target_arch = "x86_64")
))]
pub(in crate::plugins) enum Outcome {
    Captured(Capture),
    Dispatched,
}
impl Job {
    pub fn tool(&self) -> Option<&'static str> {
        match self {
            Self::Capture => None,
            Self::Action { op, .. } => match op {
                ComputerOperation::Click { .. } => Some("click"),
                ComputerOperation::Scroll { .. } => Some("scroll"),
                ComputerOperation::TypeText { .. } => Some("type_text"),
                ComputerOperation::Key { .. } => Some("press_key"),
                _ => None,
            },
        }
    }
}
pub(in crate::plugins) fn read_args(w: &SelectedWindow) -> Value {
    let mut args = json!({"pid":w.pid,"window_id":w.window_id,"include_accessibility_tree":true,"include_screenshot":true,
        "tree_format":"elements","max_depth":24,"max_elements":200,"timeout_ms":1100,
        "max_image_dimension":LIMIT,"screenshot_format":"png","verbose":false});
    if cfg!(target_os = "macos") {
        // A normal macOS editor can exceed 200 AX elements or the 1.1s walk;
        // never admit a partial tree. Increase a bounded platform budget, still
        // subject to the 12 MiB reply and outer operation deadline.
        // Pinned macOS 0.87 publishes `elements_complete:false` even on a
        // completed walk. Request the full unfiltered structured result so
        // independent walk counters and identity can prove completeness.
        args["full_output"] = json!(true);
        args["verbose"] = json!(true);
        args["max_elements"] = json!(MAC_TREE_LIMIT);
        args["max_depth"] = json!(32);
        args["timeout_ms"] = json!(2400);
        args["capture_timeout_ms"] = json!(3000);
    }
    args
}
fn sensitive(v: &Value, allow_native_scrollbar_marker: bool) -> bool {
    for k in [
        "role",
        "subrole",
        "class_name",
        "automation_id",
        "title",
        "label",
        "window_title",
        "app_name",
    ] {
        if let Some(s) = v[k].as_str() {
            let s = s.to_ascii_lowercase();
            if [
                "password",
                "passcode",
                "credential",
                "authentication",
                "verification code",
                "security prompt",
                "unlock",
                "terminal",
                "console",
                "keychain",
                "sign in",
                "login",
                "mfa",
                "密码",
                "验证码",
                "身份验证",
                "登录",
                "凭据",
                "系统授权",
            ]
            .iter()
            .any(|x| s.contains(x))
            {
                return true;
            }
        }
    }
    v["is_password"] == true
        || (v["in_web_content"] == true && !allow_native_scrollbar_marker)
        || v["modal"] == true
}
// CUA 0.87 on Windows marks non-client system scrollbars and their native
// buttons/Thumb as web content in an ordinary WinUI/Win32 window. The Windows
// provider independently verifies the exact HWND/PID and full native UIA tree
// (including webview, modal and password rejection) before capture. Do not
// generalize this exception to other controls or to macOS.
fn windows_native_scrollbar_marker(row: &Value, rows: &[Value]) -> bool {
    let native_bar = |v: &Value| {
        v["role"] == "ScrollBar"
            && matches!(
                v["automation_id"].as_str(),
                Some("NonClientVerticalScrollBar" | "NonClientHorizontalScrollBar")
            )
            && v["element_index"].as_u64().is_some()
            && v["depth"].as_u64().is_some()
            && v["url"].is_null()
    };
    if native_bar(row) {
        return true;
    }
    if !matches!(
        (row["role"].as_str(), row["automation_id"].as_str()),
        (
            Some("Button"),
            Some(
                "UpButton"
                    | "DownButton"
                    | "UpPageButton"
                    | "DownPageButton"
                    | "LeftButton"
                    | "RightButton"
                    | "LeftPageButton"
                    | "RightPageButton"
            )
        ) | (Some("Thumb"), Some("ScrollbarThumb"))
    ) {
        return false;
    }
    let Some(parent) = row["parent_index"].as_u64() else {
        return false;
    };
    let mut candidates = rows
        .iter()
        .filter(|v| v["element_index"].as_u64() == Some(parent));
    candidates.next().is_some_and(|v| {
        native_bar(v) && v["depth"].as_u64().and_then(|d| d.checked_add(1)) == row["depth"].as_u64()
    }) && candidates.next().is_none()
}
#[cfg(test)]
fn ordinary_state_for_platform(w: &SelectedWindow, v: &Value, windows: bool) -> bool {
    ordinary_state_issue(w, v, windows).is_none()
}
// Content-free diagnostic categories aid native-platform bring-up without
// exposing any window title/label, screenshot, token or raw provider error.
// CUA 0.87 macOS get_window_state calls Projection::publish(..., false)
// even for a complete AX walk, and WalkOutcome::apply separately publishes
// truncation/visited/pending counters. Full_output keeps these counters and
// all rows. Only derive completeness from that actual unfiltered proof; a
// missing/incomplete/ambiguous walk still fails closed. Windows requires the
// explicit boolean from its platform implementation.
fn mac_complete_walk(v: &Value, rows: &[Value]) -> bool {
    let count = rows.len() as u64;
    let valid_snapshot = v["snapshot_id"].as_str().is_some_and(|id| {
        id.len() == 9 && id.starts_with('s') && id[1..].bytes().all(|b| b.is_ascii_hexdigit())
    });
    v["truncated"] == false
        && v.get("truncation_reason").is_none()
        && v["nodes_pending"].as_u64() == Some(0)
        && v["nodes_visited"]
            .as_u64()
            .is_some_and(|n| n >= count && n <= 4096)
        && v["walk_elapsed_ms"].as_u64().is_some()
        && [
            "element_count",
            "total_element_count",
            "returned_element_count",
        ]
        .iter()
        .all(|k| v[k].as_u64() == Some(count))
        && v.get("observations_truncated")
            .is_none_or(|flag| flag == false)
        && valid_snapshot
        && rows
            .first()
            .is_some_and(|r| r["role"] == "AXWindow" && r["depth"].as_u64() == Some(0))
}
fn ordinary_state_issue(w: &SelectedWindow, v: &Value, windows: bool) -> Option<&'static str> {
    let tree_limit = if windows {
        WINDOWS_TREE_LIMIT
    } else {
        MAC_TREE_LIMIT
    };
    let rows = match v["elements"].as_array() {
        Some(a) if !a.is_empty() && a.len() <= tree_limit => a,
        _ => return Some("tree_missing_or_budget"),
    };
    if v["pid"].as_u64() != Some(w.pid.into())
        || v["window_id"].as_u64() != Some(w.window_id.into())
    {
        return Some("window_identity");
    }
    if v["elements_complete"] != true && (windows || !mac_complete_walk(v, rows)) {
        return Some("tree_incomplete");
    }
    if v["degraded"] == true || v["on_current_space"] == false || v["window_enabled"] == false {
        return Some("window_degraded_or_unavailable");
    }
    if v["screenshot_composited"] == true
        || v["screenshot_frame_valid"] != true
        || v.get("screenshot_error").is_some()
    {
        return Some("screenshot_frame_invalid");
    }
    if v.get("ax_host_window_id").is_some() || v.get("owned_windows").is_some() {
        return Some("alternate_or_owned_window");
    }
    if sensitive(v, false) {
        return Some("root_sensitive");
    }
    let unsafe_content = |row: &Value| {
        sensitive(row, windows && windows_native_scrollbar_marker(row, rows))
            || row["pid"].as_u64().is_some_and(|p| p != u64::from(w.pid))
            || row["url"].is_string()
    };
    if v["observations"]
        .as_array()
        .is_some_and(|r| r.iter().any(unsafe_content))
    {
        return Some("observations_sensitive_or_outside");
    }
    for r in rows {
        let role = r["role"].as_str().unwrap_or("");
        if role.is_empty()
            || matches!(
                role,
                "AXSheet" | "AXDialog" | "AXWebArea" | "AXMenu" | "Dialog" | "Menu" | "Password"
            )
        {
            return Some("tree_unsupported_role");
        }
        if unsafe_content(r) {
            return Some("tree_sensitive_or_outside");
        }
        if matches!(role, "Window" | "AXWindow") && r["depth"].as_u64().is_some_and(|d| d != 0) {
            return Some("tree_nested_window");
        }
        if role == "Edit" && r["is_password"] != false {
            return Some("tree_edit_security_unknown");
        }
    }
    None
}
fn capture_rejection(reason: &'static str) -> &'static str {
    eprintln!("AGENTLINK_CUA capture_rejected={reason}");
    BAD
}
fn png_pixels(data: &[u8], width: u16, height: u16) -> Result<Vec<u8>, &'static str> {
    let mut d = png::Decoder::new(Cursor::new(data));
    d.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    d.set_limits(png::Limits {
        bytes: 6 * 1024 * 1024,
    });
    let mut r = d.read_info().map_err(|_| BAD)?;
    if r.info().width != u32::from(width) || r.info().height != u32::from(height) {
        return Err(BAD);
    }
    let size = r
        .output_buffer_size()
        .filter(|s| *s <= 4 * usize::from(width) * usize::from(height))
        .ok_or(BAD)?;
    let mut pixels = vec![0; size];
    let info = r.next_frame(&mut pixels).map_err(|_| BAD)?;
    let pixel_len = 3 * usize::from(width) * usize::from(height);
    // EXPAND/STRIP_16 already yields contiguous 8-bit RGB for opaque RGB
    // captures. Reuse the decoder allocation rather than copying each pixel.
    if info.color_type == png::ColorType::Rgb {
        if info.buffer_size() != pixel_len {
            return Err(BAD);
        }
        pixels.truncate(pixel_len);
        return Ok(pixels);
    }
    let mut rgb = Vec::with_capacity(pixel_len);
    let n = match info.color_type {
        png::ColorType::Grayscale => 1,
        png::ColorType::GrayscaleAlpha => 2,
        png::ColorType::Rgba => 4,
        _ => return Err(BAD),
    };
    for p in pixels[..info.buffer_size()].chunks_exact(n) {
        let (color, alpha) = match p {
            [g] => ([*g; 3], 255),
            [g, a] => ([*g; 3], *a),
            [r, g, b, a] => ([*r, *g, *b], *a),
            _ => return Err(BAD),
        };
        for c in color {
            rgb.push(
                ((u16::from(c) * u16::from(alpha) + 255 * (255 - u16::from(alpha))) / 255) as u8,
            )
        }
    }
    if rgb.len() != 3 * usize::from(width) * usize::from(height) {
        return Err(BAD);
    }
    Ok(rgb)
}
fn encode_preview(rgb: &[u8], w: u16, h: u16) -> Result<ComputerFrame, &'static str> {
    // Try progressively smaller encoding sizes while retaining original aspect.
    // Exact capture hash remains that of the full native read, never the JPEG.
    // Scratch buffers belong only to this capture and are never retained
    // across frames or approvals. Reuse them between candidate encodings.
    let mut sampled = Vec::new();
    let mut bytes = Vec::new();
    for divisor in [1.0, 1.25, 1.6, 2.0] {
        let width = ((f32::from(w) / divisor).round() as u16).max(1);
        let height = ((f32::from(h) / divisor).round() as u16).max(1);
        let candidate = if width == w && height == h {
            rgb
        } else {
            sampled.clear();
            sampled.reserve(usize::from(width) * usize::from(height) * 3);
            for y in 0..usize::from(height) {
                for x in 0..usize::from(width) {
                    let i = ((y * usize::from(h) / usize::from(height)) * usize::from(w)
                        + x * usize::from(w) / usize::from(width))
                        * 3;
                    sampled.extend_from_slice(&rgb[i..i + 3]);
                }
            }
            sampled.as_slice()
        };
        for quality in [75, 55, 38] {
            bytes.clear();
            jpeg_encoder::Encoder::new(&mut bytes, quality)
                .encode(candidate, width, height, jpeg_encoder::ColorType::Rgb)
                .map_err(|_| BAD)?;
            // Base64 STANDARD uses padding. Reject oversized JPEGs before
            // allocating their encoded strings, with exactly the old bound.
            if base64::encoded_len(bytes.len(), true)
                .is_some_and(|n| n <= ComputerFrame::MAX_BASE64)
            {
                let data_base64 = STANDARD.encode(&bytes);
                let frame = ComputerFrame {
                    frame_id: RequestId::new(),
                    width,
                    height,
                    mime_type: "image/jpeg".into(),
                    data_base64,
                };
                frame.validate().map_err(|_| BAD)?;
                return Ok(frame);
            }
        }
    }
    Err("窗口画面超过传输预算")
}
pub(in crate::plugins) fn capture(
    w: &SelectedWindow,
    out: &Value,
) -> Result<Capture, &'static str> {
    let v = &out["structuredContent"];
    if out["isError"] == true {
        return Err(capture_rejection("driver_error"));
    }
    if let Some(reason) = ordinary_state_issue(w, v, cfg!(windows)) {
        if reason == "tree_incomplete" {
            // Only fixed numerical/boolean completeness evidence; never
            // include the provider's arbitrary error text or tree rows.
            eprintln!("AGENTLINK_CUA incomplete_tree elements={} pending={} visited={} elapsed_ms={} truncated={}", v["element_count"].as_u64().unwrap_or(0), v["nodes_pending"].as_u64().unwrap_or(0), v["nodes_visited"].as_u64().unwrap_or(0), v["walk_elapsed_ms"].as_u64().unwrap_or(0), v["truncated"] == true);
        }
        return Err(capture_rejection(reason));
    }
    let capture_id = v["capture_id"]
        .as_str()
        .filter(|s| {
            !s.is_empty()
                && s.len() <= 128
                && s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
        })
        .ok_or_else(|| capture_rejection("capture_id_invalid"))?
        .to_owned();
    let dim = |k: &str| {
        v[k].as_u64()
            .and_then(|n| u16::try_from(n).ok())
            .filter(|n| (1..=LIMIT).contains(n))
            .ok_or_else(|| capture_rejection("frame_dimensions_invalid"))
    };
    let width = dim("screenshot_width")?;
    let height = dim("screenshot_height")?;
    let revision = v["ui_tree_revision"]
        .as_u64()
        .ok_or_else(|| capture_rejection("tree_revision_missing"))?;
    let geometry = v["window_bounds"]
        .as_object()
        .ok_or_else(|| capture_rejection("window_geometry_missing"))?;
    if !["x", "y", "width", "height"].iter().all(|k| {
        geometry
            .get(*k)
            .and_then(Value::as_f64)
            .is_some_and(|n| n.is_finite() && n.abs() < 32768.)
    }) {
        return Err(capture_rejection("window_geometry_invalid"));
    }
    let mut images = out["content"]
        .as_array()
        .ok_or_else(|| capture_rejection("image_content_missing"))?
        .iter()
        .filter(|c| c["type"] == "image");
    let image = images
        .next()
        .ok_or_else(|| capture_rejection("image_missing"))?;
    if images.next().is_some() || image["mimeType"] != "image/png" {
        return Err(capture_rejection("image_type_or_count"));
    }
    let raw = STANDARD
        .decode(
            image["data"]
                .as_str()
                .filter(|s| s.len() <= 5 * 1024 * 1024)
                .ok_or_else(|| capture_rejection("image_budget_or_data"))?,
        )
        .map_err(|_| capture_rejection("image_encoding"))?;
    let rgb =
        png_pixels(&raw, width, height).map_err(|_| capture_rejection("png_decode_or_size"))?;
    // Only the decoded exact pixels enter the capture stamp/preview.
    drop(raw);
    let mut h = Sha256::new();
    h.update(width.to_le_bytes());
    h.update(height.to_le_bytes());
    h.update(v["window_bounds"].to_string());
    h.update(&rgb);
    // Also tie the observed accessible role/identity hierarchy to this capture.
    for row in v["elements"].as_array().ok_or(BAD)? {
        h.update(
            json!([
                row["role"],
                row["automation_id"],
                row["frame"],
                row["parent_index"],
                row["label"],
                row["enabled"],
                row["is_password"]
            ])
            .to_string(),
        );
    }
    let picture =
        encode_preview(&rgb, width, height).map_err(|_| capture_rejection("preview_budget"))?;
    Ok(Capture {
        picture,
        stamp: h.finalize().into(),
        capture_id,
        revision,
        width,
        height,
        expiry: Instant::now() + Duration::from_secs(90),
        #[cfg(any(windows, test))]
        native_bounds: PhysicalBounds::from_driver(&v["window_bounds"]),
    })
}
fn key_name(key: ComputerKey) -> (&'static str, bool) {
    match key {
        ComputerKey::Tab => ("tab", false),
        ComputerKey::ShiftTab => ("tab", true),
        ComputerKey::Enter => ("return", false),
        ComputerKey::Escape => ("escape", false),
        ComputerKey::ArrowUp => ("up", false),
        ComputerKey::ArrowDown => ("down", false),
        ComputerKey::ArrowLeft => ("left", false),
        ComputerKey::ArrowRight => ("right", false),
        ComputerKey::Home => ("home", false),
        ComputerKey::End => ("end", false),
        ComputerKey::PageUp => ("pageup", false),
        ComputerKey::PageDown => ("pagedown", false),
        ComputerKey::Backspace => ("backspace", false),
        ComputerKey::Delete => ("delete", false),
    }
}
pub(in crate::plugins) fn action_args(
    w: &SelectedWindow,
    job: &Job,
    current: &Capture,
) -> Result<(&'static str, Value), &'static str> {
    let Job::Action { op, frame } = job else {
        return Err(BAD);
    };
    if Instant::now() >= frame.expiry
        || !op.inside(&frame.picture)
        || frame.stamp != current.stamp
        || frame.width != current.width
        || frame.height != current.height
    {
        return Err(STALE);
    }
    let mut a = json!({"pid":w.pid,"window_id":w.window_id,"scope":"window","delivery_mode":"background","ui_tree_revision":current.revision});
    if cfg!(target_os = "macos") {
        a["post_action_wait"] = json!("none");
    }
    match op {
        ComputerOperation::Click {
            x, y, click_count, ..
        } => {
            a["x"] = json!(x);
            a["y"] = json!(y);
            a["coordinate_space"] =
                json!({"width":frame.picture.width,"height":frame.picture.height});
            a["capture_id"] = json!(current.capture_id);
            a["count"] = json!(click_count);
            a["button"] = json!("left");
        }
        ComputerOperation::Scroll {
            x,
            y,
            direction,
            lines,
            ..
        } => {
            a["x"] = json!(x);
            a["y"] = json!(y);
            a["coordinate_space"] =
                json!({"width":frame.picture.width,"height":frame.picture.height});
            a["direction"] = json!(match direction {
                ComputerDirection::Up => "up",
                ComputerDirection::Down => "down",
                ComputerDirection::Left => "left",
                ComputerDirection::Right => "right",
            });
            a["amount"] = json!(lines);
            a["by"] = json!("line");
            // scroll schema has no capture_id field. The fresh bound snapshot
            // and exact coordinate space still govern this read.
        }
        ComputerOperation::TypeText { text, .. } => {
            a["text"] = json!(text);
            a["literal"] = json!(true);
        }
        ComputerOperation::Key { key, .. } => {
            let (k, shift) = key_name(*key);
            a["key"] = json!(k);
            if shift {
                a["modifiers"] = json!(["shift"]);
            }
        }
        _ => return Err(BAD),
    }
    Ok((job.tool().ok_or(BAD)?, a))
}
#[cfg(any(windows, test))]
pub(super) fn native_scroll_request(
    w: &SelectedWindow,
    job: &Job,
    current: &Capture,
) -> Option<Value> {
    // Preserve the same approved pixel, verified full-frame hash and original
    // preview scaling as the CUA route. This value never leaves the target.
    let _ = action_args(w, job, current).ok()?;
    let Job::Action {
        op:
            ComputerOperation::Scroll {
                x,
                y,
                direction,
                lines,
                ..
            },
        frame,
    } = job
    else {
        return None;
    };
    let bounds = current.native_bounds?;
    let (sx, sy) = bounds.point(*x, *y, frame.picture.width, frame.picture.height)?;
    Some(
        json!({"mode":"visual_scroll","window":w,"screen_point":{"x":sx,"y":sy},"captured_bounds":{"x":bounds.x,"y":bounds.y,"width":bounds.width,"height":bounds.height},"direction":direction,"lines":lines}),
    )
}
/// CUA 0.87 public ActionResult normalizes the legacy native `path` to
/// `route` and `delivery`. It may only confirm the exact background route
/// already permitted by our separately-verified window manifest. Advisory
/// next_call/hint is never executed; content is never forwarded.
fn exact_optional_delivery_count(value: Option<&Value>, expected_text_count: Option<u64>) -> bool {
    value.is_none_or(|count| {
        expected_text_count.is_some_and(|expected| expected > 0 && count.as_u64() == Some(expected))
    })
}
fn normalized_background_dispatch(v: &Value, expected_text_count: Option<u64>) -> bool {
    let Some(obj) = v.as_object() else {
        return false;
    };
    if !obj.keys().all(|k| {
        matches!(
            k.as_str(),
            "effect"
                | "route"
                | "delivery"
                | "evidence"
                | "escalation"
                | "summary"
                | "error"
                | "committed"
                | "hint"
                | "next_call"
        )
    }) || !matches!(v["effect"].as_str(), Some("confirmed" | "unverifiable"))
        || !matches!(
            v["route"].as_str(),
            Some("accessibility" | "synthetic_events")
        )
        || !v["delivery"].as_object().is_some_and(|delivery| {
            delivery
                .keys()
                .all(|k| matches!(k.as_str(), "mode" | "delivered_count"))
                && v["delivery"]["mode"] == "background"
                && exact_optional_delivery_count(
                    delivery.get("delivered_count"),
                    expected_text_count,
                )
        })
        || v.get("error").is_some()
        || v.get("escalation").is_some()
        || !["summary", "hint"]
            .iter()
            .all(|k| v.get(k).is_none_or(Value::is_string))
        || v.get("committed")
            .is_some_and(|c| !matches!(c.as_str(), Some("committed" | "unproven")))
    {
        return false;
    }
    if v.get("next_call").is_some_and(|call| {
        !call.as_object().is_some_and(|o| {
            o.len() == 2 && call["tool"].is_string() && call["arguments"].is_object()
        })
    }) {
        return false;
    }
    let evidence = match v.get("evidence") {
        Some(items) => match items.as_array() {
            Some(items) if items.len() <= 16 => items.as_slice(),
            _ => return false,
        },
        None => &[],
    };
    if evidence.iter().any(|item| {
        !item
            .as_object()
            .is_some_and(|o| o.keys().all(|k| matches!(k.as_str(), "kind" | "detail")))
            || !matches!(
                item["kind"].as_str(),
                Some("value_readback" | "window_change")
            )
            || item.get("detail").is_some_and(|d| !d.is_string())
    }) {
        return false;
    }
    v["effect"] == "unverifiable" || !evidence.is_empty()
}

pub(in crate::plugins) fn dispatched(out: &Value, expected_text_count: Option<u64>) -> bool {
    if out.get("isError").is_some_and(|e| e != false) {
        return false;
    }
    let v = &out["structuredContent"];
    if v.get("route").is_some() {
        // Never fall back to the legacy schema when the driver advertises a
        // public normalized shape. In particular mixed/new unknown fields fail.
        let accepted = normalized_background_dispatch(v, expected_text_count);
        if !accepted {
            let allowed_route = matches!(
                v["route"].as_str(),
                Some("accessibility" | "synthetic_events")
            );
            let allowed_effect = matches!(v["effect"].as_str(), Some("confirmed" | "unverifiable"));
            eprintln!("AGENTLINK_CUA normalized_dispatch_rejected allowed_route={allowed_route} allowed_effect={allowed_effect} background={} delivery_count_matches={} evidence_present={} error_present={} escalation_present={}", v["delivery"]["mode"] == "background", exact_optional_delivery_count(v["delivery"].get("delivered_count"),expected_text_count),v.get("evidence").is_some(),v.get("error").is_some(),v.get("escalation").is_some());
        }
        return accepted;
    }
    // Only an actual native exact-window route; never HID/foreground/desktop,
    // escalation or a generic success boolean. Partial/unknown delivery fails.
    matches!(v["effect"].as_str(), Some("confirmed" | "unverifiable"))
        && v.get("escalation").is_none()
        && v.get("scope").is_none_or(|s| s == "window")
        && v.get("delivery_mode").is_none_or(|s| s == "background")
        && v["locked_input"] != true
        && v.get("partial").is_none()
        && v.get("failed_paths").is_none()
        && exact_optional_delivery_count(v.get("delivered_chars"), expected_text_count)
        && v["path"].as_str().is_some_and(|p| {
            let p = p.to_ascii_lowercase();
            matches!(
                p.as_str(),
                "pixel"
                    | "ax"
                    | "cgevent"
                    | "key_events"
                    | "postmessage"
                    | "post_message"
                    | "uia"
                    | "uia_value"
                    | "ax_insert"
                    | "ax_set_value"
                    | "ax_value"
                    | "background_pixel"
                    | "cgevent_pid"
            )
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    fn w() -> SelectedWindow {
        SelectedWindow {
            app: "mac.document.fixture".into(),
            pid: 10,
            window_id: 33,
            started_us: 100,
        }
    }
    fn synthetic(color: u8) -> Result<Value, Box<dyn std::error::Error>> {
        let mut png = Vec::new();
        {
            let mut e = png::Encoder::new(&mut png, 8, 8);
            e.set_color(png::ColorType::Rgb);
            e.set_depth(png::BitDepth::Eight);
            e.write_header()?.write_image_data(&[color; 192])?;
        }
        Ok(
            json!({"structuredContent":{"pid":10,"window_id":33,"elements_complete":true,"screenshot_frame_valid":true,"capture_id":"c1","screenshot_width":8,"screenshot_height":8,"ui_tree_revision":3,"window_bounds":{"x":5,"y":5,"width":8,"height":8},"elements":[{"role":"AXButton","label":"ordinary","automation_id":"test"}]},"content":[{"type":"image","mimeType":"image/png","data":STANDARD.encode(png)}]}),
        )
    }
    #[test]
    fn preview_reuses_rgb_and_keeps_exact_encoding_choice() -> Result<(), Box<dyn std::error::Error>>
    {
        // Independent reference for the existing nearest-neighbor/quality
        // contract; exercise both full-size and smaller-image fallback.
        fn reference(rgb: &[u8], w: u16, h: u16) -> Option<(u16, u16, String)> {
            for divisor in [1.0, 1.25, 1.6, 2.0] {
                let width = ((f32::from(w) / divisor).round() as u16).max(1);
                let height = ((f32::from(h) / divisor).round() as u16).max(1);
                let mut sampled = Vec::with_capacity(usize::from(width) * usize::from(height) * 3);
                for y in 0..usize::from(height) {
                    for x in 0..usize::from(width) {
                        let i = ((y * usize::from(h) / usize::from(height)) * usize::from(w)
                            + x * usize::from(w) / usize::from(width))
                            * 3;
                        sampled.extend_from_slice(&rgb[i..i + 3]);
                    }
                }
                for quality in [75, 55, 38] {
                    let mut bytes = Vec::new();
                    jpeg_encoder::Encoder::new(&mut bytes, quality)
                        .encode(&sampled, width, height, jpeg_encoder::ColorType::Rgb)
                        .ok()?;
                    let encoded = STANDARD.encode(bytes);
                    if encoded.len() <= ComputerFrame::MAX_BASE64 {
                        return Some((width, height, encoded));
                    }
                }
            }
            None
        }
        let mut reduced = false;
        let mut rejected = false;
        for (w, h, noisy) in [(900, 900, false), (900, 721, true), (540, 380, true)] {
            let mut rng = 2027u32;
            let rgb: Vec<u8> = (0..usize::from(w) * usize::from(h) * 3)
                .map(|_| {
                    rng ^= rng << 13;
                    rng ^= rng >> 17;
                    rng ^= rng << 5;
                    if noisy {
                        (rng & 255) as u8
                    } else {
                        113
                    }
                })
                .collect();
            let mut png = Vec::new();
            {
                let mut encoder = png::Encoder::new(&mut png, u32::from(w), u32::from(h));
                encoder.set_color(png::ColorType::Rgb);
                encoder.set_depth(png::BitDepth::Eight);
                encoder.write_header()?.write_image_data(&rgb)?;
            }
            assert_eq!(png_pixels(&png, w, h)?, rgb);
            let before = reference(&rgb, w, h);
            let after = encode_preview(&rgb, w, h)
                .ok()
                .map(|frame| (frame.width, frame.height, frame.data_base64));
            assert_eq!(after, before);
            reduced |= after
                .as_ref()
                .is_some_and(|(width, height, _)| *width < w || *height < h);
            rejected |= after.is_none();
        }
        assert!(reduced, "fixture should exercise downscaling");
        assert!(
            rejected,
            "fixture should exercise all-candidates-over-budget rejection"
        );
        for raw_len in [36_861, 36_862, 36_863, 36_864, 36_865] {
            assert_eq!(
                base64::encoded_len(raw_len, true),
                Some(STANDARD.encode(vec![0; raw_len]).len())
            );
        }
        Ok(())
    }

    #[test]
    fn png_decode_retains_alpha_compositing_and_exact_rgb() -> Result<(), Box<dyn std::error::Error>>
    {
        use png::ColorType::*;
        for (color, source, expected) in [
            (Rgb, vec![24, 55, 118], vec![24, 55, 118]),
            (Grayscale, vec![42], vec![42, 42, 42]),
            (Rgba, vec![24, 55, 118, 128], vec![139, 154, 186]),
            (GrayscaleAlpha, vec![42, 0], vec![255, 255, 255]),
        ] {
            let mut data = Vec::new();
            {
                let mut encoder = png::Encoder::new(&mut data, 1, 1);
                encoder.set_color(color);
                encoder.set_depth(png::BitDepth::Eight);
                encoder.write_header()?.write_image_data(&source)?;
            }
            assert_eq!(png_pixels(&data, 1, 1)?, expected);
            assert!(png_pixels(&data, 2, 1).is_err());
        }
        Ok(())
    }

    #[test]
    fn native_scroll_point_is_derived_from_the_exact_fresh_window_not_remote_screen_coordinates(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let mut j = synthetic(120)?;
        j["structuredContent"]["window_bounds"] = json!({"x":-100,"y":80,"width":32,"height":16});
        let c = capture(&w(), &j)?;
        let mut slot = Slot::default();
        let pic = slot.captured(c.clone());
        slot.share(pic.frame_id)?;
        let op = ComputerOperation::Scroll {
            frame_id: pic.frame_id,
            x: 4,
            y: 3,
            direction: ComputerDirection::Down,
            lines: 3,
        };
        let action = slot.take(&op)?;
        let req =
            native_scroll_request(&w(), &action, &c).ok_or("missing local exact scroll route")?;
        assert_eq!(req["screen_point"], json!({"x":-84,"y":86}));
        assert_eq!(
            req["captured_bounds"],
            json!({"x":-100,"y":80,"width":32,"height":16})
        );
        j["structuredContent"]["window_bounds"]["x"] = json!(-99);
        assert!(native_scroll_request(&w(), &action, &capture(&w(), &j)?).is_none());
        Ok(())
    }
    #[test]
    fn capture_timeout_matches_platform_driver_schema() {
        let args = read_args(&w());
        assert_eq!(args["include_screenshot"], true);
        if cfg!(target_os = "macos") {
            assert_eq!(args["timeout_ms"], 2400);
            assert_eq!(args["max_elements"], MAC_TREE_LIMIT);
            assert_eq!(args["capture_timeout_ms"], 3000);
        } else {
            assert_eq!(args["timeout_ms"], 1100);
            assert_eq!(args["max_elements"], WINDOWS_TREE_LIMIT);
            assert!(args.get("capture_timeout_ms").is_none());
        }
    }
    #[test]
    fn native_windows_nonclient_scrollbar_marker_is_narrow(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let mut j = synthetic(120)?["structuredContent"].clone();
        j["elements"] = json!([
            {"element_index":2,"role":"Document","depth":2},
            {"element_index":3,"role":"ScrollBar","automation_id":"NonClientVerticalScrollBar","depth":3,"parent_index":2,"in_web_content":true},
            {"element_index":4,"role":"Button","automation_id":"UpButton","depth":4,"parent_index":3,"in_web_content":true}
        ]);
        j["observations"] = json!([{"role":"Thumb","automation_id":"ScrollbarThumb","depth":4,"parent_index":3,"in_web_content":true}]);
        assert!(ordinary_state_for_platform(&w(), &j, true));
        assert!(!ordinary_state_for_platform(&w(), &j, false));
        for (field, value) in [
            ("automation_id", json!("WebButton")),
            ("parent_index", json!(2)),
            ("depth", json!(7)),
            ("url", json!("https://example.invalid")),
            ("is_password", json!(true)),
            ("label", json!("MFA code")),
            ("pid", json!(99)),
            ("modal", json!(true)),
        ] {
            let mut bad = j.clone();
            bad["elements"][2][field] = value;
            assert!(!ordinary_state_for_platform(&w(), &bad, true));
        }
        let mut bad = j.clone();
        bad["elements"][0]["in_web_content"] = json!(true);
        assert!(!ordinary_state_for_platform(&w(), &bad, true));
        Ok(())
    }
    #[test]
    fn capture_safety_diagnostics_use_fixed_categories_only(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let good = synthetic(120)?["structuredContent"].clone();
        assert_eq!(ordinary_state_issue(&w(), &good, false), None);
        let mut large = good.clone();
        large["elements"] = json!(vec![json!({"role":"AXButton","label":"ordinary"}); 201]);
        assert_eq!(ordinary_state_issue(&w(), &large, false), None);
        assert_eq!(
            ordinary_state_issue(&w(), &large, true),
            Some("tree_missing_or_budget")
        );
        large["elements_complete"] = json!(false);
        assert_eq!(
            ordinary_state_issue(&w(), &large, false),
            Some("tree_incomplete")
        );
        let mut unsafe_tree = good.clone();
        unsafe_tree["elements"][0]["label"] = json!("password fixture confidential text");
        assert_eq!(
            ordinary_state_issue(&w(), &unsafe_tree, false),
            Some("tree_sensitive_or_outside")
        );
        let mut invalid_frame = good.clone();
        invalid_frame["screenshot_frame_valid"] = json!(false);
        assert_eq!(
            ordinary_state_issue(&w(), &invalid_frame, false),
            Some("screenshot_frame_invalid")
        );
        Ok(())
    }
    #[test]
    fn mac_explicit_full_walk_counters_prove_completeness_without_relaxing_scope(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let mut state = synthetic(120)?["structuredContent"].clone();
        state["elements"] = json!([{"role":"AXWindow","depth":0},{"role":"AXTextArea","depth":1}]);
        state["elements_complete"] = json!(false);
        state["truncated"] = json!(false);
        state["nodes_pending"] = json!(0);
        state["nodes_visited"] = json!(3);
        state["walk_elapsed_ms"] = json!(14);
        state["element_count"] = json!(2);
        state["total_element_count"] = json!(2);
        state["returned_element_count"] = json!(2);
        state["snapshot_id"] = json!("s00000001");
        assert_eq!(ordinary_state_issue(&w(), &state, false), None);
        assert_eq!(
            ordinary_state_issue(&w(), &state, true),
            Some("tree_incomplete")
        );
        for (key, value) in [
            ("truncated", json!(true)),
            ("nodes_pending", json!(1)),
            ("nodes_visited", json!(1)),
            ("returned_element_count", json!(1)),
            ("observations_truncated", json!(true)),
            ("snapshot_id", json!("invalid")),
            ("walk_elapsed_ms", Value::Null),
        ] {
            let mut bad = state.clone();
            bad[key] = value;
            assert_eq!(
                ordinary_state_issue(&w(), &bad, false),
                Some("tree_incomplete")
            );
        }
        let mut unsafe_state = state;
        unsafe_state["elements"][1]["label"] = json!("password field");
        assert_eq!(
            ordinary_state_issue(&w(), &unsafe_state, false),
            Some("tree_sensitive_or_outside")
        );
        Ok(())
    }
    #[test]
    fn normalized_native_background_receipts_never_escalate_or_claim_effect() {
        let verified = json!({"structuredContent":{"effect":"confirmed","route":"accessibility","delivery":{"mode":"background"},"evidence":[{"kind":"value_readback","detail":"observed"}],"summary":"fixture"}});
        assert!(dispatched(&verified, None));
        let unverified = json!({"structuredContent":{"effect":"unverifiable","route":"synthetic_events","delivery":{"mode":"background"},"next_call":{"tool":"get_window_state","arguments":{}}}});
        assert!(dispatched(&unverified, None));
        for (field, value) in [
            ("route", json!("global_input")),
            ("delivery", json!({"mode":"foreground"})),
            ("delivery", json!({"mode":"background","delivered_count":1})),
            ("effect", json!("partial")),
            ("effect", json!("refused")),
            ("error", json!({"code":"unknown"})),
            ("escalation", json!({"recommended":"foreground"})),
            ("path", json!("ax")),
            ("evidence", json!([])),
            ("committed", json!("not_committed")),
        ] {
            let mut bad = verified.clone();
            bad["structuredContent"][field] = value;
            assert!(!dispatched(&bad, None), "accepted {field}");
        }
        let mut full = verified.clone();
        full["structuredContent"]["delivery"]["delivered_count"] = json!(20);
        assert!(dispatched(&full, Some(20)));
        assert!(!dispatched(&full, Some(21)));
        assert!(!dispatched(&full, None));
        let mut partial = full.clone();
        partial["structuredContent"]["effect"] = json!("partial");
        assert!(!dispatched(&partial, Some(20)));
        let mut bad = verified;
        bad["isError"] = json!(true);
        assert!(!dispatched(&bad, None));
    }
    #[test]
    fn exact_pixels_geometry_context_and_one_shot_reference(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let j = synthetic(120)?;
        let c = capture(&w(), &j)?;
        let mut slot = Slot::default();
        let picture = slot.captured(c.clone());
        let op = ComputerOperation::Click {
            frame_id: picture.frame_id,
            x: 0,
            y: 0,
            click_count: 2,
        };
        assert!(slot.preview(&op).is_err());
        slot.share(picture.frame_id)?;
        assert_eq!(slot.preview(&op)?, picture);
        let action = slot.take(&op)?;
        assert!(slot.take(&op).is_err());
        let (_, args) = action_args(&w(), &action, &c)?;
        assert_eq!(args["scope"], "window");
        assert_eq!(args["delivery_mode"], "background");
        if cfg!(target_os = "macos") {
            assert_eq!(args["post_action_wait"], "none");
        } else {
            assert!(args.get("post_action_wait").is_none());
        }
        assert_eq!(args["capture_id"], "c1");
        assert!(action_args(&w(), &action, &capture(&w(), &synthetic(121)?)?).is_err());
        let mut shifted = j.clone();
        shifted["structuredContent"]["window_bounds"]["x"] = json!(6);
        assert!(action_args(&w(), &action, &capture(&w(), &shifted)?).is_err());
        for k in ["degraded", "screenshot_composited", "modal"] {
            let mut invalid = j.clone();
            invalid["structuredContent"][k] = json!(true);
            assert!(capture(&w(), &invalid).is_err());
        }
        let mut sensitive = j.clone();
        sensitive["structuredContent"]["elements"][0]["label"] = json!("MFA verification code");
        assert!(capture(&w(), &sensitive).is_err());
        assert!(dispatched(
            &json!({"structuredContent":{"path":"pixel","effect":"unverifiable"}}),
            None
        ));
        assert!(!dispatched(
            &json!({"structuredContent":{"path":"SendInput","effect":"confirmed"}}),
            None
        ));
        assert!(!dispatched(
            &json!({"structuredContent":{"path":"pixel","effect":"partial"}}),
            None
        ));
        Ok(())
    }
}
