// Installer integration only. Never accepts a caller-supplied executable path.
#[cfg(target_os = "macos")]
pub mod macos;
#[cfg(windows)]
pub mod windows;

#[cfg(any(test, windows))]
mod path_list {
    fn comparable(s: &str) -> String {
        s.trim()
            .trim_matches('"')
            .trim_end_matches(['\\', '/'])
            .replace('/', "\\")
            .to_lowercase()
    }

    // A receipt is written only when we actually inserted this exact entry.
    pub fn append(old: &str, dir: &str) -> Option<String> {
        if old.split(';').any(|s| comparable(s) == comparable(dir)) {
            return None;
        }
        if old.is_empty() {
            Some(dir.into())
        } else {
            Some(format!("{old};{dir}"))
        }
    }
    pub fn remove(old: &str, dir: &str) -> Option<String> {
        let parts: Vec<_> = old.split(';').collect();
        if parts
            .iter()
            .filter(|s| comparable(s) == comparable(dir))
            .count()
            != 1
            || !parts.contains(&dir)
        {
            return None;
        }
        Some(
            parts
                .into_iter()
                .filter(|s| *s != dir)
                .collect::<Vec<_>>()
                .join(";"),
        )
    }
    #[cfg(test)]
    mod tests {
        use super::*;
        #[test]
        fn never_changes_existing_order_or_ownership() {
            let dir = r"D:\My Apps\AgentLink";
            let old = r"%APPDATA%\npm;C:\Tools;;";
            let new = append(old, dir).unwrap();
            assert_eq!(remove(&new, dir).as_deref(), Some(old));
            assert_eq!(append(&new, r"d:\my apps\agentlink\"), None);
            assert_eq!(remove(&format!("{new};{dir}"), dir), None);
            assert_eq!(remove(&new, r"d:\my apps\agentlink"), None);
            assert_eq!(remove(&append("", dir).unwrap(), dir).as_deref(), Some(""));
        }
    }
}
