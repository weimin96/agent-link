//! macOS native candidate discovery. Do not read window names, AX values,
//! screen pixels, unreviewed app names or any user profiles. These APIs never
//! request AX or Screen Recording access. Live process code identity is checked
//! against a reviewed app requirement; the bundle label alone is untrusted.
use super::SelectedWindow;
use core_foundation::{base::CFType, dictionary::CFDictionary, number::CFNumber, string::CFString};
use core_graphics::window::{
    create_description_from_array, create_window_list, kCGNullWindowID,
    kCGWindowListExcludeDesktopElements, kCGWindowListOptionIncludingWindow,
    kCGWindowListOptionOnScreenOnly,
};
use objc2_app_kit::NSRunningApplication;
use security_framework::os::macos::code_signing::{
    Flags, GuestAttributes, SecCode, SecRequirement,
};

const DOCUMENT_REQUIREMENT: &str = r#"(anchor apple or (anchor apple generic and (certificate leaf[field.1.2.840.113635.100.6.1.13] exists or certificate leaf[field.1.2.840.113635.100.6.1.9] exists))) and info[CFBundleDocumentTypes] exists and (info[LSApplicationCategoryType] = "public.app-category.productivity" or info[LSApplicationCategoryType] = "public.app-category.graphics-design" or info[LSApplicationCategoryType] = "public.app-category.photography")"#;
fn valid_bundle_id(id: &str) -> bool {
    id.len() <= 160
        && id.contains('.')
        && id
            .split('.')
            .all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'))
}
fn eligible_document_id(id: &str) -> bool {
    let id = id.to_ascii_lowercase();
    ![
        "password",
        "credential",
        "keepass",
        "bitwarden",
        "keychain",
        "settings",
        "preferences",
        "authenticat",
        "terminal",
        "iterm",
        "wezterm",
        "warp",
        "shell",
        "console",
        "ssh",
        "browser",
        "chrome",
        "safari",
        "firefox",
        "remote",
        "vscode",
        "jetbrains",
        "xcode",
        "keypass",
    ]
    .iter()
    .any(|word| id.contains(word))
}
fn number(d: &CFDictionary<CFString, CFType>, key: &str) -> Option<i64> {
    d.find(CFString::new(key))?.downcast::<CFNumber>()?.to_i64()
}
fn target(d: &CFDictionary<CFString, CFType>) -> Option<SelectedWindow> {
    if number(d, "kCGWindowLayer")? != 0 {
        return None;
    }
    let pid = i32::try_from(number(d, "kCGWindowOwnerPID")?).ok()?;
    let wid = u32::try_from(number(d, "kCGWindowNumber")?).ok()?;
    if pid <= 1 || wid == 0 || pid as u32 == std::process::id() {
        return None;
    }
    let app = NSRunningApplication::runningApplicationWithProcessIdentifier(pid)?;
    let id = app.bundleIdentifier()?.to_string();
    if app.isTerminated() || app.isHidden() || !valid_bundle_id(&id) {
        return None;
    }
    let builtin = matches!(
        id.as_str(),
        "com.apple.calculator" | "com.apple.TextEdit" | "com.apple.Preview"
    );
    let date = app.launchDate()?.timeIntervalSince1970() * 1_000_000.;
    if !date.is_finite() || date <= 0. {
        return None;
    }
    let mut guest = GuestAttributes::new();
    guest.set_pid(pid);
    let flags = Flags::NO_NETWORK_ACCESS;
    let code = SecCode::copy_guest_with_attribues(None, &guest, Flags::NONE).ok()?;
    let (requirement, scope) = if builtin {
        (format!("anchor apple and identifier \"{id}\""), id)
    } else {
        // Evaluate the category and document declaration as part of the live
        // process signature requirement, not an unsigned preference or a title.
        // Never classify shells, browser profiles, credential UIs or an editor
        // with an embedded development terminal as an ordinary document app.
        let location = code.path(flags).ok()?.to_path()?;
        let bundle = location
            .ancestors()
            .find(|p| p.extension().is_some_and(|e| e == "app"))?;
        if !matches!(
            bundle.parent()?.to_str()?,
            "/Applications" | "/System/Applications"
        ) || !eligible_document_id(&id)
        {
            return None;
        }
        (
            format!("identifier \"{id}\" and {DOCUMENT_REQUIREMENT}"),
            format!("mac.document.{id}"),
        )
    };
    let requirement: SecRequirement = requirement.parse().ok()?;
    code.check_validity(flags, &requirement).ok()?;
    Some(SelectedWindow {
        app: scope,
        pid: pid as u32,
        started_us: date.round() as u64,
        window_id: wid,
    })
}
pub(in crate::plugins) fn candidates() -> Result<Vec<SelectedWindow>, String> {
    let ids = create_window_list(
        kCGWindowListOptionOnScreenOnly | kCGWindowListExcludeDesktopElements,
        kCGNullWindowID,
    )
    .ok_or("无法读取本机窗口编号")?;
    let descriptions = create_description_from_array(ids).ok_or("无法确认本机窗口归属")?;
    Ok(descriptions
        .iter()
        .filter_map(|info| target(&info))
        .take(32)
        .collect())
}
pub(in crate::plugins) fn check(selected: &SelectedWindow) -> bool {
    // Exact single window, never substitution by front window or app name.
    let Some(ids) = create_window_list(kCGWindowListOptionIncludingWindow, selected.window_id)
    else {
        return false;
    };
    let Some(rows) = create_description_from_array(ids) else {
        return false;
    };
    rows.len() == 1 && rows.get(0).and_then(|i| target(&i)).as_ref() == Some(selected)
}
/// Never activate an app. An approved write is eligible only when the operator
/// has brought this exact ordinary window to the front themselves.
pub(in crate::plugins) fn foreground(w: &SelectedWindow) -> bool {
    if !NSRunningApplication::runningApplicationWithProcessIdentifier(w.pid as i32)
        .is_some_and(|a| a.isActive())
    {
        return false;
    }
    let Some(ids) = create_window_list(
        kCGWindowListOptionOnScreenOnly | kCGWindowListExcludeDesktopElements,
        kCGNullWindowID,
    ) else {
        return false;
    };
    let Some(rows) = create_description_from_array(ids) else {
        return false;
    };
    rows.iter()
        .find(|r| number(r, "kCGWindowLayer") == Some(0))
        .is_some_and(|r| {
            number(&r, "kCGWindowNumber") == Some(w.window_id.into())
                && number(&r, "kCGWindowOwnerPID") == Some(w.pid.into())
        })
}
/// The pinned driver's compact tree omits empty strings and may trim text. Do not
/// infer blankness from absence. Independently read ONLY the unique selected
/// native document, never titles/other controls, and return a boolean. Never
/// call an AX mutation, activate a window, or ask macOS to prompt for access.
pub(in crate::plugins) fn document_equals(
    w: &SelectedWindow,
    identifier: Option<&str>,
    expected: &str,
    cancel: &tokio::sync::watch::Receiver<bool>,
) -> bool {
    document_equals_checked(w, identifier, expected, cancel) == Some(true)
}
fn document_equals_checked(
    w: &SelectedWindow,
    identifier: Option<&str>,
    expected: &str,
    cancel: &tokio::sync::watch::Receiver<bool>,
) -> Option<bool> {
    use accessibility::{AXAttribute, AXUIElement, AXUIElementAttributes};
    use core_graphics::window::kCGWindowListOptionAll;
    let live = || !*cancel.borrow() && cancel.has_changed().is_ok();
    if !live() || expected.len() > 512 || !check(w) {
        return None;
    }
    // AXWindows does not expose a public numeric CGWindowID. Correlate only
    // when BOTH authorities name exactly one application window, across spaces.
    let ids = create_window_list(
        kCGWindowListOptionAll | kCGWindowListExcludeDesktopElements,
        kCGNullWindowID,
    )?;
    let rows = create_description_from_array(ids)?;
    let mut owned = rows.iter().filter(|r| {
        number(r, "kCGWindowOwnerPID") == Some(w.pid.into())
            && number(r, "kCGWindowLayer") == Some(0)
    });
    let only = owned.next()?;
    if number(&only, "kCGWindowNumber") != Some(w.window_id.into()) || owned.next().is_some() {
        return None;
    }
    let app = AXUIElement::application(i32::try_from(w.pid).ok()?);
    app.set_messaging_timeout(0.2).ok()?;
    let windows = app.windows().ok()?;
    if windows.len() != 1 {
        return None;
    }
    let root = windows.get(0)?;
    let focused = app
        .attribute(&AXAttribute::new(&CFString::new("AXFocusedUIElement")))
        .ok()?
        .downcast::<AXUIElement>()?;
    focused.set_messaging_timeout(0.2).ok()?;
    if focused.window().ok()? != *root
        || root.subrole().ok()? != "AXStandardWindow"
        || focused.role().ok()? != "AXTextArea"
        || !bool::from(focused.enabled().ok()?)
        || !focused.is_settable(&AXAttribute::value()).ok()?
    {
        return None;
    }
    if let Some(id) = identifier {
        if focused.identifier().ok()? != id {
            return None;
        }
    }
    let n = focused
        .attribute(&AXAttribute::new(&CFString::new("AXNumberOfCharacters")))
        .ok()?
        .downcast::<CFNumber>()?
        .to_i64()?;
    // No existing document is read merely because it happens to be selected.
    if !live() || n != expected.encode_utf16().count() as i64 {
        return None;
    }
    let value = focused.value().ok()?.downcast::<CFString>()?;
    Some(live() && value == CFString::new(expected) && check(w))
}
// AXTextArea can implement both writable text attributes but omit AXEnabled
// (Apple TextEdit returns kAXErrorAttributeUnsupported = -25205). This is not
// a disabled field. Only that exact native status with two affirmative setter
// capabilities admits the already independently scoped/focused text area.
fn editable_text_area(
    enabled: Result<bool, accessibility::Error>,
    value: bool,
    selection: bool,
) -> bool {
    value && selection && matches!(enabled, Ok(true) | Err(accessibility::Error::Ax(-25205)))
}
#[cfg(test)]
#[test]
fn editable_text_area_requires_positive_native_editability() {
    assert!(editable_text_area(Ok(true), true, true));
    assert!(editable_text_area(
        Err(accessibility::Error::Ax(-25205)),
        true,
        true
    ));
    assert!(!editable_text_area(Ok(false), true, true));
    assert!(!editable_text_area(
        Err(accessibility::Error::Ax(-25204)),
        true,
        true
    ));
    assert!(!editable_text_area(
        Err(accessibility::Error::Ax(-25205)),
        true,
        false
    ));
}

/// Background keyboard delivery must still be attached to a verified
/// ordinary, focused control inside the exact selected top-level window.
pub(in crate::plugins) fn visual_focus(w: &SelectedWindow, text: bool) -> bool {
    use accessibility::{AXAttribute, AXUIElement, AXUIElementAttributes};
    fn probe(w: &SelectedWindow, text: bool) -> Option<bool> {
        if !check(w) || !foreground(w) {
            return None;
        }
        let app = AXUIElement::application(i32::try_from(w.pid).ok()?);
        app.set_messaging_timeout(0.2).ok()?;
        // Only one candidate AX window for keyboard input: no ambiguity
        // across tabs, sheets or other application windows.
        let windows = app.windows().ok()?;
        if windows.len() != 1 {
            return None;
        }
        let root = windows.get(0)?;
        if root.subrole().ok()? != "AXStandardWindow" {
            return None;
        }
        let focused = app
            .attribute(&AXAttribute::new(&CFString::new("AXFocusedUIElement")))
            .ok()?
            .downcast::<AXUIElement>()?;
        if focused.window().ok()? != *root {
            return None;
        }
        let role = focused.role().ok()?.to_string();
        let secure = focused
            .subrole()
            .ok()
            .is_some_and(|s| s.to_string().contains("Secure"));
        if secure {
            return None;
        }
        if text {
            if role != "AXTextArea" {
                return None;
            }
            let value = focused.is_settable(&AXAttribute::value()).ok()?;
            let selection = focused
                .is_settable(&AXAttribute::new(&CFString::new("AXSelectedText")))
                .ok()?;
            if !editable_text_area(focused.enabled().map(bool::from), value, selection) {
                return None;
            }
        }
        Some(matches!(
            role.as_str(),
            "AXTextArea"
                | "AXButton"
                | "AXRadioButton"
                | "AXCheckBox"
                | "AXList"
                | "AXTable"
                | "AXRow"
                | "AXScrollArea"
                | "AXWindow"
                | "AXGroup"
                | "AXOutline"
        ))
    }
    probe(w, text) == Some(true)
}
pub(in crate::plugins) fn check_host_signer() -> Result<(), String> {
    let requirement=match (option_env!("APPLE_TEAM_ID"), option_env!("AGENTLINK_LOCAL_HOST_CERT_SHA1")) {
       (Some(team),None) if team.len()==10 && team.bytes().all(|b|b.is_ascii_uppercase()||b.is_ascii_digit())=>
          format!("identifier \"dev.agentlink.desktop\" and anchor apple generic and certificate leaf[field.1.2.840.113635.100.6.1.13] exists and certificate leaf[subject.OU] = \"{team}\""),
       // Only an explicitly pinned local build. Bind both ends: a different
       // leaf issued by the same root is not the same local signing identity.
       (None,Some(hash)) if hash.len()==40&&hash.bytes().all(|b|b.is_ascii_hexdigit())=>
          format!("identifier \"dev.agentlink.desktop\" and certificate root = H\"{hash}\" and certificate leaf = H\"{hash}\""),
       _=>return Err("当前 AgentLink 构建未唯一固定可信签名身份，不能操作本机窗口".into())
    };
    let req = requirement.parse().map_err(|_| "应用签名要求无效")?;
    SecCode::for_self(Flags::NONE)
        .and_then(|code| code.check_validity(Flags::NO_NETWORK_ACCESS, &req))
        .map_err(|_| "当前 AgentLink 未通过本构建固定的签名身份核验，不能操作本机窗口".into())
}
