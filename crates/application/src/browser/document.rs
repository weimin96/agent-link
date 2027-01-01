//! An anonymous HTML document with a bounded set of same-origin controls.
//! No script execution, hidden parameters, credentials or page-provided instructions.
use agentlink_domain::{DomainError, ErrorCode};
use agentlink_protocol::{
    BrowserNavigationRequest, BrowserReadRequest, DocumentAction, DocumentControl,
};

pub struct PublicDocument {
    pub text: String,
    pub controls: Vec<DocumentControl>,
}
pub struct DocumentView {
    pub source: String,
    pub controls: Vec<DocumentControl>,
    pub observed: std::time::Instant,
}
/// Opaque to external callers: only a validated source or a selected,
/// target-reviewed control can construct a destination with a query.
pub struct ApprovedDocumentAddress {
    url: String,
    pub(super) share_controls: bool,
}
impl ApprovedDocumentAddress {
    pub fn as_str(&self) -> &str {
        &self.url
    }
    pub(super) fn plain(url: &BrowserNavigationRequest) -> Result<Self, DomainError> {
        super::reader::validate(url)?;
        Ok(Self {
            url: url.url.clone(),
            share_controls: false,
        })
    }
    pub(super) fn from_control(
        request: &BrowserReadRequest,
        view: Option<&DocumentView>,
    ) -> Result<Self, DomainError> {
        request.validate()?;
        let denied = || {
            DomainError::new(
                ErrorCode::RequestConflict,
                "document control is stale or was not approved for this page",
            )
        };
        match &request.action {
            None | Some(DocumentAction::Inspect) => Ok(Self {
                url: request.url.clone(),
                share_controls: request.action.is_some(),
            }),
            Some(action) => {
                let view = view
                    .filter(|v| {
                        v.source == request.url
                            && v.observed.elapsed() < std::time::Duration::from_secs(120)
                    })
                    .ok_or_else(denied)?;
                match action {
                    DocumentAction::Follow{target} if view.controls.iter().any(|c| matches!(c,DocumentControl::Link{target:t,..} if t==target)) =>
                        Ok(Self {url:target.clone(),share_controls:true}),
                    DocumentAction::Search{target,field,text} if view.controls.iter().any(|c| matches!(c,DocumentControl::Search{target:t,field:f,..} if t==target && field==f)) => {
                        let mut url=reqwest::Url::parse(target).map_err(|_|denied())?;
                        url.query_pairs_mut().append_pair(field,text);
                        Ok(Self{url:url.to_string(),share_controls:false})
                    }
                    _ => Err(denied()),
                }
            }
        }
    }
}

pub(super) fn controls(html: &str, source: &str) -> Vec<DocumentControl> {
    let doc = dom_query::Document::from(html);
    // A base URL/target or form-associated elements outside their parent form
    // change native semantics. Don't guess their destinations or successful fields.
    if !doc.select("base").is_empty() {
        return vec![];
    }
    let associated = !doc.select("[form]").is_empty();
    // Validate the original form before visibility pruning: a hidden subtree
    // can still contribute successful controls to native GET serialization.
    for form in doc.select("form").iter() {
        if !form.select("input:not([type=search]),input[hidden],button[name],textarea,select,object,fieldset,script,template,[hidden],[inert],[aria-hidden=true],[formaction],[formmethod]").is_empty() {
            form.remove();
        }
    }
    doc.select("script,noscript,style,template,[hidden],[inert],[aria-hidden=true],iframe,object,svg,[contenteditable],dialog").remove();
    let Ok(origin) = reqwest::Url::parse(source) else {
        return vec![];
    };
    let destination = |raw: &str| -> Option<String> {
        let u = origin.join(raw).ok()?;
        let value = u.as_str();
        if value.len() > 512
            || origin.origin() != u.origin()
            || value.contains('?')
            || value.contains('#')
        {
            return None;
        }
        BrowserNavigationRequest {
            url: value.to_owned(),
        }
        .validate()
        .ok()?;
        Some(value.to_owned())
    };
    let mut result = vec![];
    for node in doc.select("a[href],form").iter() {
        if let Some(control) = (|| {
            if node.is("a") {
                if node.has_attr("download") || node.has_attr("ping") {
                    return None;
                }
                let label = super::reader::clean_text(&node.text(), 64);
                if label.is_empty() {
                    return None;
                }
                let target = destination(&node.attr("href")?)?;
                Some(DocumentControl::Link { label, target })
            } else {
                if associated || !node.attr_or("method","get").eq_ignore_ascii_case("GET")
                    || node.has_attr("target") || !node.select("[formaction],[formmethod],select,textarea,fieldset,object,input:not([type=search]),button[name]").is_empty() {return None;}
                let input = node.select("input");
                if input.length()!=1 || !input.is("input[type=search][name]:not([disabled]):not([readonly]):not([value]):not([list])") || input.has_attr("autocomplete") && input.attr_or("autocomplete","").as_ref()!="off" {return None;}
                let field = input.attr("name")?.to_string();
                if !agentlink_protocol::public_search_field(&field) {
                    return None;
                }
                let target = destination(&node.attr_or("action", source))?;
                Some(DocumentControl::Search {
                    label: "站内搜索".into(),
                    target,
                    field,
                })
            }
        })() {
            if control.validate().is_ok() && !result.contains(&control) {
                result.push(control);
            }
            if result.len() == DocumentControl::MAX {
                break;
            }
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_same_origin_clean_links_and_one_uncredentialed_search() -> Result<(), DomainError> {
        let home = "https://public.example/start";
        let html = r#"<h1>Home</h1><a href="/guide">Read guide</a><a href="https://other.example/x">foreign</a>
        <a href="/signed?token=secret">token</a><a href="/dl" download>download</a><aside hidden><a href="/hidden">Hidden</a></aside>
        <form action="/search" method=get><input name=query type=search><button>Find</button></form>
        <form action="/write" method=post><input name=q type=search></form>
        <form action="/secret"><input name=q type=search><div hidden><input type=hidden name=token value=z></div></form>
        <form action="/auth"><input name=q type=search><input type=password></form>
        <form action="/override"><input name=q type=search><button formaction="/delete">Go</button></form>"#;
        let entries = controls(html, home);
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].target(), "https://public.example/guide");
        assert_eq!(entries[1].target(), "https://public.example/search");
        assert!(controls(&format!("<base href='/other/'>{html}"), home).is_empty());
        let search = |field: &str| BrowserReadRequest {
            url: home.into(),
            action: Some(DocumentAction::Search {
                target: entries[1].target().into(),
                field: field.into(),
                text: "测 试".into(),
            }),
        };
        let mut view = DocumentView {
            source: home.into(),
            controls: entries.clone(),
            observed: std::time::Instant::now(),
        };
        assert!(ApprovedDocumentAddress::from_control(&search("query"), None).is_err());
        assert!(ApprovedDocumentAddress::from_control(&search("other"), Some(&view)).is_err());
        let query = ApprovedDocumentAddress::from_control(&search("query"), Some(&view))?;
        assert!(query.as_str().ends_with("?query=%E6%B5%8B+%E8%AF%95"));
        view.observed -= std::time::Duration::from_secs(121);
        assert!(ApprovedDocumentAddress::from_control(&search("query"), Some(&view)).is_err());
        Ok(())
    }
}
