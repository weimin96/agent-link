//! Parse bounded semantic controls from an admitted application. Only reviewed
//! opaque control names cross this semantic API; image disclosure is separate.
//! Changed/ambiguous/unclassified context fails shut.
use super::{document_buttons, SelectedWindow};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

pub(in crate::plugins) struct Frame {
    pub controls: BTreeMap<String, String>,
    pub observations: Vec<String>,
    meters: BTreeMap<String, Option<([u8; 32], f64)>>,
    /// Private slot and bounded content digests, never returned over IPC.
    pub note: Option<([u8; 32], [u8; 32])>,
    transitions: BTreeMap<String, ([u8; 32], bool)>,
    pub digest: [u8; 32],
    pub revision: u64,
}
const BAD: &str = "selected native window changed or cannot be safely classified";
fn ordinary(name: &str) -> bool {
    matches!(
        name,
        "AXWindow"
            | "AXGroup"
            | "AXSplitGroup"
            | "AXLayoutArea"
            | "AXScrollArea"
            | "AXToolbar"
            | "AXStaticText"
            | "AXButton"
            | "AXRadioButton"
            | "AXCheckBox"
            | "AXPopUpButton"
            | "AXTextField"
            | "AXImage"
            | "AXSplitter"
            | "AXRadioGroup"
            | "AXValueIndicator"
            | "AXMenuButton"
            | "AXTextArea"
            | "AXLayoutItem"
            | "AXList"
            | "AXCell"
            | "AXRow"
            | "AXTable"
            | "AXColumn"
    )
}
pub(in crate::plugins) fn inspect_args(w: &SelectedWindow) -> Value {
    json!({"pid":w.pid,"window_id":w.window_id,"include_accessibility_tree":true,"include_screenshot":false,"tree_format":"elements","max_depth":20,"max_elements":160,"timeout_ms":850,"verbose":false})
}
pub(in crate::plugins) fn generic(w: &SelectedWindow) -> bool {
    w.app.starts_with("mac.document.")
}
pub(in crate::plugins) fn field(w: &SelectedWindow, name: &str) -> bool {
    (w.app == "com.apple.TextEdit" && name == "empty-note")
        || (generic(w) && name == "empty-document")
}
pub(in crate::plugins) fn navigation(w: &SelectedWindow, name: &str) -> bool {
    if generic(w) && document_buttons::named(name).is_some() {
        return true;
    }
    generic(w)
        && name
            .strip_prefix("expand-section-")
            .or_else(|| name.strip_prefix("select-tab-"))
            .is_some_and(|n| {
                n.parse::<u8>()
                    .is_ok_and(|i| (1..=12).contains(&i) && n == i.to_string())
            })
}
pub(in crate::plugins) fn manifest(w: &SelectedWindow, control: Option<&str>) -> Value {
    let mut tools = vec!["health_report", "check_permissions", "get_window_state"];
    if let Some(key) = control {
        if field(w, key) {
            tools.push("set_value");
        } else if w.app == "com.apple.calculator" || navigation(w, key) {
            tools.push("click");
        }
    }
    json!({"version":1,"mode":"bounded","expires_after":"20s","idle_timeout":"12s","allow":{"tools":tools},"resources":{"desktop":{"windows":[{"pid":w.pid,"window_id":w.window_id}]}}})
}
/// Candidate index for an independent exact AX read. The caller must first
/// pass the full protected-tree filter in frame(); this alone grants nothing.
pub(in crate::plugins) fn document_row(w: &SelectedWindow, v: &Value) -> Option<usize> {
    if w.app != "com.apple.TextEdit" && !generic(w) {
        return None;
    }
    let rows = v["elements"].as_array()?;
    if rows
        .iter()
        .filter(|r| r["role"] == "AXWindow" && r["subrole"] == "AXStandardWindow")
        .count()
        != 1
        || rows
            .iter()
            .any(|r| r["role"] == "AXTextField" || r["role"] == "AXTabGroup")
    {
        return None;
    }
    let mut areas = rows
        .iter()
        .enumerate()
        .filter(|(_, r)| r["role"] == "AXTextArea");
    let (i, r) = areas.next()?;
    if areas.next().is_some()
        || r["enabled"] != true
        || !r["frame"].is_object()
        || (generic(w) && !visible_named(r, rows))
    {
        return None;
    }
    Some(i)
}
pub(in crate::plugins) fn frame(w: &SelectedWindow, v: &Value) -> Result<Frame, &'static str> {
    let readonly =
        generic(w) || matches!(w.app.as_str(), "com.apple.TextEdit" | "com.apple.Preview");
    if (!readonly && w.app != "com.apple.calculator")
        || v["pid"].as_u64() != Some(w.pid.into())
        || v["window_id"].as_u64() != Some(w.window_id.into())
        || v["degraded"] == true
        || v.get("ax_host_window_id").is_some()
        || v["on_current_space"] == false
        || v["elements_complete"] != true
        || v.get("capture_id").is_some_and(|id| !id.is_null())
    {
        return Err(BAD);
    }
    let rows = v["elements"]
        .as_array()
        .filter(|r| !r.is_empty() && r.len() <= 160)
        .ok_or(BAD)?;
    let revision = v["ui_tree_revision"].as_u64().ok_or(BAD)?;
    let snapshot = v["snapshot_id"]
        .as_str()
        .filter(|t| {
            t.len() == 9 && t.starts_with('s') && t[1..].bytes().all(|b| b.is_ascii_hexdigit())
        })
        .ok_or(BAD)?;
    let mut controls = BTreeMap::new();
    let mut digest = Sha256::new();
    let mut counts = BTreeMap::<&str, usize>::new();
    let mut note = None;
    let mut transitions = BTreeMap::new();
    let mut seen_disclosures = 0;
    let mut seen_tabs = 0;
    let mut meters: BTreeMap<String, Option<([u8; 32], f64)>> = BTreeMap::new();
    let mut duplicates = std::collections::BTreeSet::new();
    let groups: Vec<_> = rows.iter().filter(|r| r["role"] == "AXTabGroup").collect();
    let safe_document = rows.iter().filter(|r| r["role"] == "AXWindow").count() == 1
        && rows
            .iter()
            .any(|r| r["role"] == "AXWindow" && r["subrole"] == "AXStandardWindow")
        && !rows.iter().any(|r| {
            r["role"] == "AXTextField"
                && !r["label"]
                    .as_str()
                    .is_some_and(document_buttons::routine_field)
        });
    let single_note = (w.app == "com.apple.TextEdit" || (generic(w) && safe_document))
        && rows
            .iter()
            .filter(|r| r["role"] == "AXWindow" && r["subrole"] == "AXStandardWindow")
            .count()
            == 1
        && rows.iter().filter(|r| r["role"] == "AXTextArea").count() == 1
        && !rows
            .iter()
            .any(|r| matches!(r["role"].as_str(), Some("AXTextField" | "AXTabGroup")));
    for row in rows {
        let role = row["role"].as_str().ok_or(BAD)?;
        if !(ordinary(role)
            || (readonly
                && matches!(
                    role,
                    "AXScrollBar"
                        | "AXIncrementor"
                        | "AXSlider"
                        | "AXTabGroup"
                        | "AXOutline"
                        | "AXDisclosureTriangle"
                        | "AXHeading"
                )))
            || row["is_password"] == true
            || row["in_web_content"] == true
            || row["url"].is_string()
            || row["modal"] == true
            || row["subrole"].as_str().is_some_and(|s| {
                s.contains("Secure") || s.contains("Dialog") || s.contains("Sheet")
            })
        {
            return Err(BAD);
        }
        if generic(w) {
            // Detect a renamed/replaced document or a materially altered tree
            // between owner inspection and approval; no raw labels cross IPC.
            digest.update(
                json!([
                    role,
                    row.get("subrole"),
                    row.get("automation_id"),
                    row.get("title"),
                    row.get("label"),
                    row.get("enabled"),
                    row.get("parent_index"),
                    row.get("frame")
                ])
                .to_string()
                .as_bytes(),
            );
            digest.update([0]);
        }
        if readonly {
            // No names, values, titles, or element tokens leave a read-only scope.
            let category = match role {
                "AXButton" | "AXRadioButton" | "AXCheckBox" => "buttons",
                "AXTextField" | "AXTextArea" => "text-controls",
                "AXList" | "AXTable" => "lists",
                _ => "other-controls",
            };
            *counts.entry(category).or_default() += 1;
            if generic(w) && safe_document {
                // Only a uniquely identified, visible control with a native
                // expansion state and AXPress is eligible, never a blind click.
                if role == "AXButton"
                    && visible_named(row, rows)
                    && row["actions"]
                        .as_array()
                        .is_some_and(|v| v.iter().any(|a| a == "AXPress"))
                {
                    if let Some(cmd) = row["label"].as_str().and_then(document_buttons::button) {
                        let t = token(row, snapshot)?;
                        if controls.insert(cmd.id.to_string(), t.to_string()).is_some() {
                            duplicates.insert(cmd.id.to_string());
                        }
                    }
                }
                if matches!(role, "AXSlider" | "AXIncrementor") && visible_named(row, rows) {
                    if let (Some(kind), Some(n)) = (
                        row["label"].as_str().and_then(document_buttons::meter),
                        meter_number(&row["value"]),
                    ) {
                        if (kind == "zoom" && role == "AXSlider")
                            || (kind == "page" && role == "AXIncrementor")
                        {
                            let proof = slot_stamp(row, token(row, snapshot)?);
                            digest.update(proof);
                            digest.update(n.to_bits().to_le_bytes());
                            meters
                                .entry(kind.to_owned())
                                .and_modify(|entry| *entry = None)
                                .or_insert(Some((proof, n)));
                        }
                    }
                }
                let expanded = row["expanded"].as_bool().or_else(|| {
                    if role != "AXDisclosureTriangle" {
                        return None;
                    }
                    match row["value"].as_str() {
                        Some("0") => Some(false),
                        Some("1") => Some(true),
                        _ => match &row["value"] {
                            v if v == "true" => Some(true),
                            v if v == "false" => Some(false),
                            v => v.as_bool(),
                        },
                    }
                });
                let nav = if matches!(role, "AXButton" | "AXDisclosureTriangle") {
                    expanded.map(|active| {
                        seen_disclosures += 1;
                        ("expand-section", seen_disclosures, active)
                    })
                } else if role == "AXRadioButton"
                    && groups.len() == 1
                    && row["parent_index"]
                        .as_u64()
                        .is_some_and(|p| groups[0]["element_index"].as_u64() == Some(p))
                {
                    row["selected"].as_bool().map(|active| {
                        seen_tabs += 1;
                        ("select-tab", seen_tabs, active)
                    })
                } else {
                    None
                };
                if let Some((kind, ordinal, state)) = nav {
                    if ordinal <= 12
                        && visible_named(row, rows)
                        && row["actions"]
                            .as_array()
                            .is_some_and(|l| l.iter().any(|a| a == "AXPress"))
                    {
                        let token = token(row, snapshot)?;
                        let name = format!("{kind}-{ordinal}");
                        let slot = slot_stamp(row, token);
                        digest.update(slot);
                        digest.update([state as u8]);
                        transitions.insert(name.clone(), (slot, state));
                        if !state {
                            controls.insert(name, token.to_owned());
                        }
                    }
                }
            }
            if single_note
                && role == "AXTextArea"
                && row["enabled"] == true
                && row["frame"].is_object()
                && (!generic(w) || visible_named(row, rows))
            {
                if let (Some(value), Some(token)) = (
                    row["value"].as_str().filter(|v| v.len() <= 512),
                    row["element_token"].as_str(),
                ) {
                    let (generation, n) = token.split_once(':').ok_or(BAD)?;
                    if generation != snapshot
                        || n.is_empty()
                        || n.len() > 4
                        || !n.bytes().all(|b| b.is_ascii_digit())
                    {
                        return Err(BAD);
                    }
                    let stamp = json!([
                        role,
                        n,
                        row.get("automation_id"),
                        row.get("frame"),
                        row.get("parent_index")
                    ]);
                    let slot: [u8; 32] = if generic(w) {
                        slot_stamp(row, token)
                    } else {
                        Sha256::digest(stamp.to_string().as_bytes()).into()
                    };
                    note = Some((slot, Sha256::digest(value.as_bytes()).into()));
                    digest.update(slot);
                    digest.update(value.as_bytes());
                    if value.is_empty() {
                        controls.insert(
                            if generic(w) {
                                "empty-document"
                            } else {
                                "empty-note"
                            }
                            .into(),
                            token.to_owned(),
                        );
                    }
                }
            }
            continue;
        }
        // Bind the next single-use handle to the observed state without retaining
        // the contents. Exclude tokens/generation counters which change per read.
        let stamp = json!([
            role,
            row.get("subrole"),
            row.get("automation_id"),
            row.get("value"),
            row.get("label"),
            row.get("enabled"),
            row.get("frame"),
            row.get("parent_index")
        ]);
        digest.update(stamp.to_string().as_bytes());
        digest.update([0]);
        if role != "AXButton"
            || row["enabled"] == false
            || !row["actions"]
                .as_array()
                .is_some_and(|a| a.iter().any(|x| x == "AXPress"))
        {
            continue;
        }
        let id = row["automation_id"].as_str().unwrap_or("");
        let key = match id {
            "com.apple.calculator.additionButton" => Some("add".to_owned()),
            "com.apple.calculator.subtractionButton" => Some("subtract".into()),
            "com.apple.calculator.multiplicationButton" => Some("multiply".into()),
            "com.apple.calculator.divisionButton" => Some("divide".into()),
            "com.apple.calculator.equalButton" => Some("equals".into()),
            "com.apple.calculator.clearButton" | "com.apple.calculator.allClearButton" => {
                Some("clear".into())
            }
            _ => row["label"]
                .as_str()
                .filter(|s| s.len() == 1 && s.bytes().all(|b| b.is_ascii_digit()))
                .map(|d| format!("digit-{d}")),
        };
        if let Some(key) = key {
            let token = row["element_token"].as_str().ok_or(BAD)?;
            let Some((s, n)) = token.split_once(':') else {
                return Err(BAD);
            };
            if s != snapshot
                || n.len() > 4
                || n.is_empty()
                || !n.bytes().all(|b| b.is_ascii_digit())
                || controls.insert(key, token.to_owned()).is_some()
            {
                return Err(BAD);
            }
        }
    }
    for name in duplicates {
        controls.remove(&name);
    }
    let unique = controls.values().collect::<std::collections::BTreeSet<_>>();
    if unique.len() != controls.len()
        || (!readonly && controls.is_empty())
        || controls.len() + counts.len() > 32
    {
        return Err(BAD);
    }
    Ok(Frame {
        controls,
        transitions,
        meters,
        note,
        observations: counts
            .into_iter()
            .map(|(k, n)| format!("readonly-{k}-{n}"))
            .collect(),
        digest: digest.finalize().into(),
        revision,
    })
}
// Never send the identifier, label, position, or element token to the peer.
fn visible_named(row: &Value, rows: &[Value]) -> bool {
    let Some(id) = row["automation_id"]
        .as_str()
        .filter(|s| !s.is_empty() && s.len() <= 256)
    else {
        return false;
    };
    let rect = &row["frame"];
    row["enabled"] == true
        && row["hidden"] != true
        && row["offscreen"] != true
        && rows
            .iter()
            .filter(|r| r["automation_id"].as_str() == Some(id))
            .count()
            == 1
        && rect["width"]
            .as_f64()
            .or_else(|| rect["w"].as_f64())
            .is_some_and(|n| n > 0.)
        && rect["height"]
            .as_f64()
            .or_else(|| rect["h"].as_f64())
            .is_some_and(|n| n > 0.)
}
fn token<'a>(row: &'a Value, snapshot: &str) -> Result<&'a str, &'static str> {
    let t = row["element_token"].as_str().ok_or(BAD)?;
    let (generation, n) = t.split_once(':').ok_or(BAD)?;
    if generation != snapshot
        || n.is_empty()
        || n.len() > 4
        || !n.bytes().all(|b| b.is_ascii_digit())
    {
        return Err(BAD);
    }
    Ok(t)
}
fn slot_stamp(row: &Value, t: &str) -> [u8; 32] {
    Sha256::digest(
        json!([
            row["role"],
            row["automation_id"],
            if row["role"] == "AXTextArea" {
                None
            } else {
                row.get("label")
            },
            row["frame"],
            row.get("parent_index"),
            t.split_once(':').map(|(_, n)| n)
        ])
        .to_string(),
    )
    .into()
}
fn meter_number(v: &Value) -> Option<f64> {
    let n = v.as_f64().or_else(|| {
        let s = v.as_str()?.trim();
        if s.len() > 16 {
            return None;
        }
        s.trim_end_matches('%').trim().parse::<f64>().ok()
    })?;
    (n.is_finite() && (0.0..=1_000_000.0).contains(&n)).then_some(n)
}
pub(in crate::plugins) fn activated(after: &Frame, before: &Frame, name: &str) -> bool {
    if let Some(cmd) = document_buttons::named(name) {
        return matches!((before.meters.get(cmd.meter),after.meters.get(cmd.meter)),(Some(Some((a,x))),Some(Some((b,y)))) if a==b&&document_buttons::progressed(cmd,*x,*y));
    }
    matches!((before.transitions.get(name),after.transitions.get(name)),(Some((a,false)),Some((b,true))) if a==b)
}
pub(in crate::plugins) fn note_matches(frame: &Frame, before: &Frame, text: &str) -> bool {
    let expected: [u8; 32] = Sha256::digest(text.as_bytes()).into();
    matches!((frame.note,before.note), (Some((slot,value)),Some((previous,_))) if slot==previous && value==expected)
}
pub(in crate::plugins) fn verified_press(v: &Value) -> bool {
    v["verified"] == true
        && v["effect"] == "confirmed"
        && v["evidence"].as_array().is_some_and(|entries| {
            entries
                .iter()
                .any(|e| e["kind"] == "accessibility_readback")
        })
}
#[cfg(test)]
mod tests {
    use super::*;
    fn win() -> SelectedWindow {
        SelectedWindow {
            app: "com.apple.calculator".into(),
            pid: 42,
            started_us: 93,
            window_id: 8,
        }
    }
    fn sample() -> Value {
        json!({"pid":42,"window_id":8,"ui_tree_revision":2,"elements_complete":true,"snapshot_id":"s00000001","elements":[{"role":"AXButton","label":"2","actions":["AXPress"],"element_token":"s00000001:1","value":"local-only"}]})
    }
    #[test]
    fn sensitive_ambiguous_or_replaced_window_is_not_actionable() {
        let w = win();
        let parsed = frame(&w, &sample());
        assert!(parsed.is_ok());
        if let Ok(parsed) = parsed {
            assert_eq!(
                parsed.controls.get("digit-2").map(String::as_str),
                Some("s00000001:1")
            );
            assert_eq!(parsed.revision, 2);
            assert_ne!(parsed.digest, [0; 32]);
        }
        for (k, v) in [
            ("pid", json!(41)),
            ("window_id", json!(9)),
            ("degraded", json!(true)),
            ("elements_complete", json!(false)),
            ("ax_host_window_id", json!(9)),
        ] {
            let mut s = sample();
            s[k] = v;
            assert!(frame(&w, &s).is_err());
        }
        for (k, v) in [
            ("role", json!("AXSheet")),
            ("subrole", json!("AXSecureTextField")),
            ("in_web_content", json!(true)),
            ("element_token", json!("s00000002:1")),
        ] {
            let mut s = sample();
            s["elements"][0][k] = v;
            assert!(frame(&w, &s).is_err());
        }
        let mut s = sample();
        let row = s["elements"][0].clone();
        if let Some(a) = s["elements"].as_array_mut() {
            a.push(row);
        }
        assert_eq!(s["elements"].as_array().map(Vec::len), Some(2));
        assert!(frame(&w, &s).is_err());
    }
    #[test]
    fn document_apps_export_counts_never_values_titles_or_writable_references(
    ) -> Result<(), &'static str> {
        for app in ["com.apple.TextEdit", "com.apple.Preview"] {
            let mut w = win();
            w.app = app.into();
            let mut s = sample();
            s["elements"][0]["value"] = json!("confidential-local-only");
            let f = frame(&w, &s)?;
            assert!(f.controls.is_empty());
            assert_eq!(f.observations, ["readonly-buttons-1"]);
            s["elements"][0]["subrole"] = json!("AXSecureTextField");
            assert!(frame(&w, &s).is_err());
        }
        Ok(())
    }
    #[test]
    fn only_single_identified_blank_textedit_document_offers_fill_and_requires_exact_readback(
    ) -> Result<(), &'static str> {
        let mut w = win();
        w.app = "com.apple.TextEdit".into();
        let mut state = sample();
        let area = json!({"role":"AXTextArea","value":"","enabled":true,"element_token":"s00000001:2","frame":{"x":0,"y":0,"w":200,"h":100},"parent_index":0});
        state["elements"] = json!([{"role":"AXWindow","subrole":"AXStandardWindow"},area]);
        let before = frame(&w, &state)?;
        assert!(before.controls.contains_key("empty-note"));
        assert_eq!(
            manifest(&w, Some("empty-note"))["allow"]["tools"],
            json!([
                "health_report",
                "check_permissions",
                "get_window_state",
                "set_value"
            ])
        );
        state["elements"][1]["value"] = json!("已填写");
        let after = frame(&w, &state)?;
        assert!(after.controls.is_empty() && note_matches(&after, &before, "已填写"));
        assert!(!note_matches(&after, &before, "不同值"));
        state["elements"][1]["frame"]["x"] = json!(5);
        assert!(!note_matches(&frame(&w, &state)?, &before, "已填写"));
        state["elements"] = json!([{"role":"AXWindow","subrole":"AXStandardWindow"},area,area]);
        assert!(frame(&w, &state)?.controls.is_empty());
        state["elements"] = json!([{"role":"AXWindow","subrole":"AXStandardWindow"},area,{"role":"AXTextField","subrole":"AXSecureTextField"}]);
        assert!(frame(&w, &state).is_err());
        Ok(())
    }
    #[test]
    fn ordinary_signed_document_uses_typed_handles_and_verifies_exact_post_state(
    ) -> Result<(), &'static str> {
        let mut w = win();
        w.app = "mac.document.example.Drawing".into();
        let mut s = sample();
        let root = json!({"role":"AXWindow","subrole":"AXStandardWindow","element_index":0});
        let area = json!({"role":"AXTextArea","automation_id":"canvas-notes","enabled":true,"element_token":"s00000001:1","frame":{"x":2,"y":1,"w":180,"h":65},"parent_index":0});
        let button = json!({"role":"AXDisclosureTriangle","automation_id":"palette-header","value":"0","enabled":true,"actions":["AXPress"],"element_token":"s00000001:2","frame":{"x":2,"y":75,"w":60,"h":25},"parent_index":0});
        s["elements"] = json!([root, area, button]);
        assert_eq!(document_row(&w, &s), Some(1));
        // The real compact driver omits an empty value. That is NOT proof of blankness.
        assert!(!frame(&w, &s)?.controls.contains_key("empty-document"));
        s["elements"][1]["value"] = json!("");
        let before = frame(&w, &s)?;
        assert_eq!(before.controls.len(), 2);
        assert!(before.controls.contains_key("empty-document"));
        assert!(before.controls.contains_key("expand-section-1"));
        let export = format!("{:?}{:?}", before.observations, before.controls.keys());
        assert!(!export.contains("canvas") && !export.contains("palette"));
        for (key, tool) in [
            ("empty-document", "set_value"),
            ("expand-section-1", "click"),
        ] {
            assert_eq!(
                manifest(&w, Some(key))["allow"]["tools"],
                json!([
                    "health_report",
                    "check_permissions",
                    "get_window_state",
                    tool
                ])
            );
        }
        s["elements"][2]["value"] = json!("1");
        let after = frame(&w, &s)?;
        assert!(activated(&after, &before, "expand-section-1"));
        assert!(!after.controls.contains_key("expand-section-1"));
        s["elements"][2]["automation_id"] = json!("different");
        assert!(!activated(&frame(&w, &s)?, &before, "expand-section-1"));
        s["elements"][1]["value"] = json!(" 你好 ");
        s["elements"][1]["label"] = json!("你好"); // upstream may derive label from value
        assert!(note_matches(&frame(&w, &s)?, &before, " 你好 "));
        assert!(!note_matches(&frame(&w, &s)?, &before, "你好"));
        s["elements"][1]["is_password"] = json!(true);
        assert!(frame(&w, &s).is_err());
        s["elements"] = json!([root, area, area]);
        assert_eq!(document_row(&w, &s), None);
        s["elements"] = json!([root, area, button]);
        s["elements"][2]["automation_id"] = json!("canvas-notes");
        assert!(frame(&w, &s)?.controls.is_empty());
        Ok(())
    }
    #[test]
    fn tab_is_bound_to_the_unique_native_tab_strip_not_a_named_radio_button(
    ) -> Result<(), &'static str> {
        let mut w = win();
        w.app = "mac.document.example.Drawing".into();
        let mut s = sample();
        s["elements"] = json!([
            {"role":"AXWindow","subrole":"AXStandardWindow","element_index":0},
            {"role":"AXTabGroup","element_index":1},
            {"role":"AXRadioButton","element_index":2,"parent_index":1,"element_token":"s00000001:2","actions":["AXPress"],"automation_id":"view-A","enabled":true,"selected":false,"frame":{"x":0,"y":0,"w":2,"h":3}}
        ]);
        let before = frame(&w, &s)?;
        assert!(before.controls.contains_key("select-tab-1"));
        s["elements"][2]["selected"] = json!(true);
        assert!(activated(&frame(&w, &s)?, &before, "select-tab-1"));
        s["elements"][2]["parent_index"] = json!(0);
        assert!(!activated(&frame(&w, &s)?, &before, "select-tab-1"));
        s["elements"][2]["selected"] = json!(false);
        assert!(frame(&w, &s)?.controls.is_empty());
        Ok(())
    }
    #[test]
    fn document_buttons_require_matching_witness_not_just_a_successful_dispatch(
    ) -> Result<(), &'static str> {
        let mut w = win();
        w.app = "mac.document.example.Drawing".into();
        let mut s = sample();
        let b = json!({"role":"AXButton","automation_id":"ToolbarZoom","enabled":true,"label":"放大","actions":["AXPress"],"element_token":"s00000001:2","frame":{"x":3,"y":1,"w":20,"h":20}});
        let m = json!({"role":"AXSlider","automation_id":"Meter","enabled":true,"label":"缩放比例","value":"100%","element_token":"s00000001:3","frame":{"x":2,"y":1,"w":40,"h":20}});
        s["elements"] = json!([{"role":"AXWindow","subrole":"AXStandardWindow"},b,m]);
        let before = frame(&w, &s)?;
        let mut sensitive = s.clone();
        sensitive["elements"]
            .as_array_mut()
            .ok_or(BAD)?
            .push(json!({"role":"AXTextField","label":"Verification code"}));
        assert!(!frame(&w, &sensitive)?.controls.contains_key("zoom-in"));
        sensitive["elements"][3]["label"] = json!("查找");
        assert!(frame(&w, &sensitive)?.controls.contains_key("zoom-in"));
        assert!(before.controls.contains_key("zoom-in"));
        assert!(!activated(&before, &before, "zoom-in"));
        s["elements"][2]["value"] = json!("125%");
        assert!(activated(&frame(&w, &s)?, &before, "zoom-in"));
        s["elements"][2]["automation_id"] = json!("replacement");
        assert!(!activated(&frame(&w, &s)?, &before, "zoom-in"));
        s["elements"][1]["label"] = json!("放大 customer-123");
        assert!(frame(&w, &s)?.controls.is_empty());
        let mut duplicate = b.clone();
        duplicate["automation_id"] = json!("OtherZoom");
        duplicate["element_token"] = json!("s00000001:4");
        s["elements"] = json!([{"role":"AXWindow","subrole":"AXStandardWindow"},b,duplicate]);
        assert!(frame(&w, &s)?.controls.is_empty());
        Ok(())
    }
    #[test]
    fn no_capture_no_input_by_default_and_no_fake_ack() {
        let w = win();
        assert_eq!(inspect_args(&w)["include_screenshot"], false);
        assert_eq!(
            manifest(&w, None)["allow"]["tools"],
            json!(["health_report", "check_permissions", "get_window_state"])
        );
        assert_eq!(
            manifest(&w, Some("digit-2"))["resources"],
            json!({"desktop":{"windows":[{"pid":42,"window_id":8}]}})
        );
        assert!(!verified_press(
            &json!({"verified":true,"effect":"confirmed"})
        ));
        assert!(!verified_press(&json!({"success":true})));
    }
}
