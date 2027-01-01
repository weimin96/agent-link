//! Static document reader: a single exact HTTPS or target-local HTTP GET without cookies, redirect
//! following, page scripts or subresources. Its output stays on the target until
//! an owner has reviewed the exact redacted excerpt proposed for disclosure.
use super::document::{ApprovedDocumentAddress, PublicDocument};
use agentlink_domain::DomainError;
use agentlink_domain::ErrorCode;
use agentlink_protocol::BrowserNavigationRequest;
use std::time::Duration;

const MAX_BYTES: usize = 65536;
pub const MAX_CHARS: usize = 1200;
fn failed() -> DomainError {
    DomainError::new(
        ErrorCode::CapabilityUnavailable,
        "document could not be read within the approved scope",
    )
}
pub(super) fn validate(request: &BrowserNavigationRequest) -> Result<(), DomainError> {
    // The canonical URL contract permits HTTP only on literal 127.0.0.1
    // with an explicit non-default port; no DNS resolution or proxy is needed.
    request.validate()
}
pub(super) async fn read(request: &BrowserNavigationRequest) -> Result<String, DomainError> {
    validate(request)?;
    let client = client_for(&request.url)?;
    fetch(&client, request).await
}
fn base() -> reqwest::ClientBuilder {
    reqwest::Client::builder()
        .https_only(true)
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
        .referer(false)
        .connect_timeout(Duration::from_secs(5))
        .timeout(Duration::from_secs(10))
}
fn client_for(url: &str) -> Result<reqwest::Client, DomainError> {
    // The only non-TLS destination validated by ApprovedDocumentAddress is
    // the target's loopback dev server. Never send a local request to an
    // environment or system HTTP proxy, even when one is configured.
    let builder = if url.starts_with("http://127.0.0.1:") {
        base().https_only(false).no_proxy()
    } else {
        base()
    };
    builder.build().map_err(|_| failed())
}
async fn fetch(
    client: &reqwest::Client,
    request: &BrowserNavigationRequest,
) -> Result<String, DomainError> {
    validate(request)?;
    Ok(
        fetch_document(client, &ApprovedDocumentAddress::plain(request)?)
            .await?
            .text,
    )
}
pub(super) async fn document(
    address: &ApprovedDocumentAddress,
) -> Result<PublicDocument, DomainError> {
    fetch_document(&client_for(address.as_str())?, address).await
}
async fn fetch_document(
    client: &reqwest::Client,
    address: &ApprovedDocumentAddress,
) -> Result<PublicDocument, DomainError> {
    let mut response = client
        .get(address.as_str())
        .header(reqwest::header::ACCEPT, "text/html, text/plain")
        .send()
        .await
        .map_err(|_| failed())?;
    if response.status() != reqwest::StatusCode::OK
        || response.url().as_str() != address.as_str()
        || response
            .content_length()
            .is_some_and(|n| n > MAX_BYTES as u64)
    {
        return Err(failed());
    }
    let mime = response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|x| x.to_str().ok())
        .unwrap_or("")
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    if !matches!(mime.as_str(), "text/plain" | "text/html") {
        return Err(failed());
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| failed())? {
        if chunk.len() > MAX_BYTES.saturating_sub(bytes.len()) {
            return Err(failed());
        }
        bytes.extend_from_slice(&chunk);
    }
    let source = address.as_str().to_owned();
    let interactive = address.share_controls;
    tokio::task::spawn_blocking(move || {
        let doc = std::str::from_utf8(&bytes).map_err(|_| failed())?;
        let controls = if interactive && mime == "text/html" {
            super::document::controls(doc, &source)
        } else {
            vec![]
        };
        let text = excerpt(&mime, doc).or_else(|e| {
            if controls.is_empty() {
                Err(e)
            } else {
                Ok("页面仅包含导航或搜索控件。".into())
            }
        })?;
        Ok(PublicDocument { text, controls })
    })
    .await
    .map_err(|_| failed())?
}
fn excerpt(mime: &str, text: &str) -> Result<String, DomainError> {
    let source = if mime == "text/html" {
        let dom = dom_query::Document::from(text);
        dom.select("script,style,noscript,template,form,input,button,label,select,textarea,output,iframe,object,svg,canvas,[hidden],[inert],[aria-hidden=true],[contenteditable]").remove();
        // This is a static source excerpt, not a rendered accessibility tree.
        let body = dom.select_single("body");
        body.formatted_text().to_string()
    } else {
        text.to_owned()
    };
    let preview = clean_text(&source, MAX_CHARS);
    if preview.is_empty() {
        return Err(failed());
    }
    Ok(preview)
}
pub(super) fn clean_text(source: &str, limit: usize) -> String {
    let clean=source.chars().map(|c|if c.is_control()||matches!(c,'\u{061c}'|'\u{200b}'..='\u{200f}'|'\u{202a}'..='\u{202e}'|'\u{2060}'..='\u{206f}'){' '}else{c}).collect::<String>();
    let clean = agentlink_runtime::redact_sensitive_output(&clean);
    clean
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(limit)
        .collect::<String>()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn inert_excerpt_excludes_active_form_hidden_and_bidi_content() -> Result<(), DomainError> {
        let html = r#"<main><h1>真实标题</h1><form><input value=secret><p>personal</p></form><script>fetch('/private')</script><p aria-hidden="true">hidden</p><template>old</template><p>可见正文</p></main>"#;
        let got = excerpt("text/html", html)?;
        assert!(got.contains("真实标题") && got.contains("可见正文"));
        for excluded in ["personal", "secret", "fetch", "hidden", "old"] {
            assert!(!got.contains(excluded))
        }
        assert_eq!(
            excerpt("text/plain", &"中".repeat(1300))?.chars().count(),
            MAX_CHARS
        );
        Ok(())
    }
}

#[cfg(all(test, unix))]
#[tokio::test]
#[ignore = "needs openssl/python3 for an isolated TLS fixture; never alters system trust"]
async fn exact_tls_static_read_without_redirects_or_active_requests(
) -> Result<(), Box<dyn std::error::Error>> {
    use std::process::Stdio;
    use tokio::io::{AsyncBufReadExt, BufReader};
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    let cert = std::process::Command::new("openssl")
        .current_dir(root)
        .args([
            "req",
            "-x509",
            "-newkey",
            "rsa:2048",
            "-nodes",
            "-keyout",
            "key",
            "-out",
            "cert",
            "-subj",
            "/CN=localhost",
            "-days",
            "1",
            "-addext",
            "subjectAltName=IP:127.0.0.1",
            "-addext",
            "basicConstraints=critical,CA:FALSE",
        ])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()?;
    assert!(cert.success());
    let source = r#"import ssl, http.server
class F(http.server.BaseHTTPRequestHandler):
 def do_GET(self):
  with open('visited','a') as f:f.write(self.path+'\n')
  if self.path=='/redirect':
   self.send_response(302);self.send_header('Location','/secret');self.end_headers();return
  if self.path=='/oversized':
   self.send_response(200);self.send_header('Content-Type','text/plain');self.send_header('Content-Length','80000');self.end_headers();return
  assert 'Cookie' not in self.headers and 'Authorization' not in self.headers
  body=b"<h1>Local test</h1><img src='/leak'><script>fetch('/leak')</script><input value='fake-secret'><p>Approved paragraph</p><a href='/next'>Next</a><form action='/search'><input type='search' name='q'></form>"
  if self.path=='/next': body=b'<p>Arrived after link</p>'
  if self.path=='/search?q=hello+world': body=b'<p>Found hello world</p>'
  self.send_response(200);self.send_header('Set-Cookie','test=unsafe');self.send_header('Content-Type','text/html');self.send_header('Content-Length',str(len(body)));self.end_headers();self.wfile.write(body)
 def log_message(self,*a):pass
s=http.server.HTTPServer(('127.0.0.1',0),F);context=ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER);context.load_cert_chain('cert','key');s.socket=context.wrap_socket(s.socket,server_side=True);print(s.server_port,flush=True);s.serve_forever()
"#;
    let mut child = tokio::process::Command::new("python3")
        .current_dir(root)
        .args(["-u", "-c", source])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()?;
    let port = tokio::time::timeout(
        Duration::from_secs(4),
        BufReader::new(child.stdout.take().ok_or("no port")?)
            .lines()
            .next_line(),
    )
    .await??
    .ok_or("no port")?
    .parse::<u16>()?;
    let url = |p: &str| BrowserNavigationRequest {
        url: format!("https://127.0.0.1:{port}/{p}"),
    };
    assert!(read(&url("untrusted")).await.is_err());
    // Only this test's client trusts this temp CA. NO certificate-bypass flags.
    let client = base()
        .add_root_certificate(reqwest::Certificate::from_pem(&std::fs::read(
            root.join("cert"),
        )?)?)
        .build()?;
    let text = fetch(&client, &url("page")).await?;
    assert!(text.contains("Approved paragraph"));
    assert!(!text.contains("fake-secret"));
    assert!(!text.contains("fetch"));
    use super::document::DocumentView;
    use agentlink_protocol::{BrowserReadRequest, DocumentAction};
    let interaction = |action| BrowserReadRequest {
        url: url("page").url,
        action: Some(action),
    };
    let source =
        ApprovedDocumentAddress::from_control(&interaction(DocumentAction::Inspect), None)?;
    let page = fetch_document(&client, &source).await?;
    assert_eq!(page.controls.len(), 2);
    let view = DocumentView {
        source: source.as_str().into(),
        controls: page.controls,
        observed: std::time::Instant::now(),
    };
    let follow = interaction(DocumentAction::Follow {
        target: url("next").url,
    });
    let linked = fetch_document(
        &client,
        &ApprovedDocumentAddress::from_control(&follow, Some(&view))?,
    )
    .await?;
    assert_eq!(linked.text, "Arrived after link");
    let search = interaction(DocumentAction::Search {
        target: url("search").url,
        field: "q".into(),
        text: "hello world".into(),
    });
    let result = fetch_document(
        &client,
        &ApprovedDocumentAddress::from_control(&search, Some(&view))?,
    )
    .await?;
    assert!(result.controls.is_empty());
    assert_eq!(result.text, "Found hello world");
    assert!(fetch(&client, &url("redirect")).await.is_err());
    assert!(fetch(&client, &url("oversized")).await.is_err());
    assert_eq!(
        std::fs::read_to_string(root.join("visited"))?,
        "/page\n/page\n/next\n/search?q=hello+world\n/redirect\n/oversized\n"
    );
    child.kill().await?;
    Ok(())
}
