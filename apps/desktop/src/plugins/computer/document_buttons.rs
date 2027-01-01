//! Public command names are fixed document-navigation semantics, never a raw
//! app title or accessibility label. No submit, execute, export, auth or IO.
#[derive(Clone, Copy, serde::Serialize)]
pub(super) struct Command {
    pub id: &'static str,
    pub labels: &'static [&'static str],
    pub meter: &'static str,
    pub direction: i8,
}
pub(super) const COMMANDS: &[Command] = &[
    Command {
        id: "zoom-in",
        labels: &["Zoom in", "放大", "放大显示"],
        meter: "zoom",
        direction: 1,
    },
    Command {
        id: "zoom-out",
        labels: &["Zoom out", "缩小", "缩小显示"],
        meter: "zoom",
        direction: -1,
    },
    Command {
        id: "next-page",
        labels: &["Next page", "下一页"],
        meter: "page",
        direction: 1,
    },
    Command {
        id: "previous-page",
        labels: &["Previous page", "上一页"],
        meter: "page",
        direction: -1,
    },
];
pub(super) fn named(id: &str) -> Option<Command> {
    COMMANDS.iter().copied().find(|c| c.id == id)
}
pub(super) fn button(label: &str) -> Option<Command> {
    COMMANDS.iter().copied().find(|c| {
        c.labels
            .iter()
            .any(|v| v.eq_ignore_ascii_case(label.trim()))
    })
}
pub(super) fn meter(label: &str) -> Option<&'static str> {
    [
        ("zoom", &["Zoom", "Zoom level", "缩放", "缩放比例"][..]),
        ("page", &["Page number", "页码"][..]),
    ]
    .iter()
    .find_map(|(k, labels)| {
        labels
            .iter()
            .any(|v| v.eq_ignore_ascii_case(label.trim()))
            .then_some(*k)
    })
}
/// A visible unidentified single-line input can be an account or verification
/// prompt. Ignore it only if the app explicitly marks a routine document UI.
pub(super) fn routine_field(label: &str) -> bool {
    meter(label).is_some()
        || ["search", "find", "查找", "搜索"]
            .iter()
            .any(|s| s.eq_ignore_ascii_case(label.trim()))
}
pub(super) fn subject(command: Command, scope: &str) -> String {
    format!("{scope} · {}（只按一次；无法核实页码或缩放变化时停止电脑操作，不重试。批准后切回此窗口。）", command.labels[1])
}
pub(super) fn progressed(command: Command, before: f64, after: f64) -> bool {
    if !before.is_finite() || !after.is_finite() || before < 0. || after < 0. {
        return false;
    }
    if command.meter == "page" {
        before.fract() == 0. && after - before == f64::from(command.direction)
    } else if command.direction > 0 {
        after > before
    } else {
        after < before
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn no_private_text_or_unsafe_fuzzy_labels() {
        for label in [
            "Next",
            "Next page · private-user",
            "同意",
            "Confirm",
            "Save",
            "Submit",
            "Zoom in\nfile.pdf",
            "Execute",
        ] {
            assert!(button(label).is_none())
        }
        assert_eq!(button("zoom IN").map(|v| v.id), Some("zoom-in"));
        assert!(named("next-page").is_some_and(|c| progressed(c, 3., 4.)
            && !progressed(c, 3., 5.)
            && !progressed(c, 3., 3.)));
        assert_eq!(meter("Acme zoom level"), None);
    }
}
