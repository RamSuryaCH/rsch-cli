//! `web_fetch`: read a web page as text. Guarded against server-side request forgery (SSRF): the host
//! must resolve only to public addresses, each redirect is checked again, and the connection is pinned
//! to the address that was checked so DNS cannot change between the check and the request.
//! Set `RSCH_WEB_ALLOW_PRIVATE=1` to allow localhost and private networks (for local docs or dev servers).

use anyhow::{anyhow, bail, Result};
use async_trait::async_trait;
use regex::Regex;
use rsch_core::tool::arg_str;
use rsch_core::{Risk, Tool, ToolContext, ToolSpec};
use serde_json::{json, Value};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::time::Duration;

const MAX_BODY: usize = 2 * 1024 * 1024;
const MAX_REDIRECTS: usize = 5;

fn blocked_v4(ip: Ipv4Addr) -> bool {
    let o = ip.octets();
    ip.is_loopback()
        || ip.is_private()
        || ip.is_link_local() // includes the 169.254.169.254 cloud metadata address
        || ip.is_unspecified()
        || ip.is_broadcast()
        || ip.is_multicast()
        || ip.is_documentation()
        || (o[0] == 100 && (o[1] & 0xc0) == 64) // 100.64.0.0/10 carrier-grade NAT
        || o[0] == 0
        || o[0] >= 240
}

fn blocked_v6(ip: Ipv6Addr) -> bool {
    if let Some(v4) = ip.to_ipv4_mapped() {
        return blocked_v4(v4);
    }
    let s = ip.segments();
    ip.is_loopback()
        || ip.is_unspecified()
        || ip.is_multicast()
        || (s[0] & 0xfe00) == 0xfc00 // unique local fc00::/7
        || (s[0] & 0xffc0) == 0xfe80 // link-local fe80::/10
}

pub fn blocked(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v) => blocked_v4(v),
        IpAddr::V6(v) => blocked_v6(v),
    }
}

#[derive(Debug)]
pub struct Fetched {
    pub final_url: String,
    pub status: u16,
    pub content_type: String,
    pub text: String,
}

pub async fn fetch(url: &str, allow_private: bool) -> Result<Fetched> {
    fetch_with(url, &|ip| !allow_private && blocked(ip)).await
}

/// Like [`fetch`], with the address policy supplied by the caller. Every hop is checked against it.
pub async fn fetch_with(
    url: &str,
    is_blocked: &(dyn Fn(IpAddr) -> bool + Sync),
) -> Result<Fetched> {
    let mut url = reqwest::Url::parse(url).map_err(|e| anyhow!("invalid URL: {e}"))?;
    for _ in 0..=MAX_REDIRECTS {
        if !matches!(url.scheme(), "http" | "https") {
            bail!("only http and https URLs are allowed");
        }
        if !url.username().is_empty() || url.password().is_some() {
            bail!("URLs with embedded credentials are not allowed");
        }
        let host = url
            .host_str()
            .ok_or_else(|| anyhow!("URL has no host"))?
            .to_string();
        let port = url.port_or_known_default().unwrap_or(80);
        let addrs: Vec<std::net::SocketAddr> =
            tokio::net::lookup_host((host.trim_matches(['[', ']']), port))
                .await?
                .collect();
        if addrs.is_empty() {
            bail!("could not resolve {host}");
        }
        if let Some(a) = addrs.iter().find(|a| is_blocked(a.ip())) {
            bail!("{host} resolves to a private or reserved address ({}); blocked to prevent access to internal services", a.ip());
        }
        let mut b = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(20))
            .user_agent(concat!("rsch/", env!("CARGO_PKG_VERSION")));
        if url
            .host()
            .is_some_and(|h| matches!(h, url::Host::Domain(_)))
        {
            b = b.resolve(&host, addrs[0]);
        }
        let mut resp = b
            .build()?
            .get(url.clone())
            .send()
            .await
            .map_err(|e| anyhow!("request failed: {e}"))?;
        if resp.status().is_redirection() {
            let loc = resp
                .headers()
                .get(reqwest::header::LOCATION)
                .and_then(|v| v.to_str().ok())
                .ok_or_else(|| anyhow!("redirect without Location"))?;
            url = url
                .join(loc)
                .map_err(|e| anyhow!("bad redirect target: {e}"))?;
            continue;
        }
        let status = resp.status().as_u16();
        let ct = resp
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_lowercase();
        let mut body: Vec<u8> = vec![];
        let mut truncated = false;
        while let Some(chunk) = resp.chunk().await? {
            body.extend_from_slice(&chunk);
            if body.len() > MAX_BODY {
                body.truncate(MAX_BODY);
                truncated = true;
                break;
            }
        }
        let is_text = ct.is_empty()
            || ct.contains("text/")
            || ct.contains("json")
            || ct.contains("xml")
            || ct.contains("javascript");
        if !is_text {
            bail!("not a text page (content-type: {ct}), {} bytes", body.len());
        }
        let raw = String::from_utf8_lossy(&body).to_string();
        let mut text = if ct.contains("html") {
            html_to_text(&raw)
        } else {
            raw
        };
        if truncated {
            text.push_str("\n[page truncated at 2 MB]");
        }
        return Ok(Fetched {
            final_url: url.to_string(),
            status,
            content_type: ct,
            text,
        });
    }
    bail!("too many redirects")
}

fn decode_entities(s: &str) -> String {
    s.replace("&nbsp;", " ")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&amp;", "&")
}

pub fn html_to_text(html: &str) -> String {
    let drop = Regex::new(r"(?is)<script.*?</script>|<style.*?</style>|<noscript.*?</noscript>|<title.*?</title>|<!--.*?-->").unwrap();
    let block = Regex::new(r"(?i)</?(p|div|br|li|ul|ol|h[1-6]|tr|table|section|article|header|footer|pre|blockquote)[^>]*>").unwrap();
    let tag = Regex::new(r"(?s)<[^>]*>").unwrap();
    let title = Regex::new(r"(?is)<title[^>]*>(.*?)</title>")
        .unwrap()
        .captures(html)
        .map(|c| decode_entities(c[1].trim()));
    let s = drop.replace_all(html, "");
    let s = block.replace_all(&s, "\n");
    let s = tag.replace_all(&s, "");
    let s = decode_entities(&s);
    let mut out = String::new();
    let mut blank = 0;
    for line in s.lines() {
        let l = line.split_whitespace().collect::<Vec<_>>().join(" ");
        if l.is_empty() {
            blank += 1;
            if blank > 1 {
                continue;
            }
        } else {
            blank = 0;
        }
        out.push_str(&l);
        out.push('\n');
    }
    match title {
        Some(t) if !t.is_empty() => format!("# {t}\n\n{}", out.trim()),
        _ => out.trim().to_string(),
    }
}

pub struct WebFetch;

#[async_trait]
impl Tool for WebFetch {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "web_fetch".into(),
            description: "Fetch a web page or API response and return it as text (HTML is converted). GET only, max 2 MB. Private and local addresses are blocked.".into(),
            parameters: json!({"type":"object","properties":{"url":{"type":"string"}},"required":["url"]}),
            plugin: Some("web".into()),
            risk: Risk::Network,
        }
    }
    async fn run(&self, _ctx: &ToolContext, a: Value) -> Result<String> {
        let allow = matches!(
            std::env::var("RSCH_WEB_ALLOW_PRIVATE").as_deref(),
            Ok("1") | Ok("true")
        );
        let f = fetch(arg_str(&a, "url")?, allow).await?;
        Ok(format!(
            "URL: {}\nStatus: {}\n\n{}",
            f.final_url, f.status, f.text
        ))
    }
    fn preview(&self, _ctx: &ToolContext, a: &Value) -> Option<String> {
        Some(format!("GET {}", a.get("url")?.as_str()?))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[test]
    fn blocks_internal_ranges() {
        for ip in [
            "127.0.0.1",
            "10.1.2.3",
            "172.16.0.1",
            "192.168.1.1",
            "169.254.169.254",
            "0.0.0.0",
            "100.64.0.1",
            "::1",
            "fd00::1",
            "fe80::1",
            "::ffff:127.0.0.1",
            "::ffff:169.254.169.254",
        ] {
            assert!(blocked(ip.parse().unwrap()), "{ip}");
        }
        for ip in [
            "8.8.8.8",
            "1.1.1.1",
            "93.184.216.34",
            "2606:4700:4700::1111",
        ] {
            assert!(!blocked(ip.parse().unwrap()), "{ip}");
        }
    }

    #[test]
    fn html_becomes_readable_text() {
        let t = html_to_text("<html><head><title>Docs &amp; more</title><style>x{}</style></head><body><h1>Hi</h1><script>evil()</script><p>One <b>two</b></p><!-- c --></body></html>");
        assert!(t.starts_with("# Docs & more"));
        assert!(t.contains("Hi") && t.contains("One two"));
        assert!(!t.contains("evil") && !t.contains("x{}"));
    }

    async fn serve_once(response: &'static str) -> u16 {
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = l.local_addr().unwrap().port();
        tokio::spawn(async move {
            while let Ok((mut s, _)) = l.accept().await {
                let mut buf = [0u8; 2048];
                let _ = s.read(&mut buf).await;
                let _ = s.write_all(response.as_bytes()).await;
            }
        });
        port
    }

    #[tokio::test]
    async fn private_hosts_are_refused_by_default() {
        let port = serve_once("HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: 2\r\nConnection: close\r\n\r\nhi").await;
        let e = fetch(&format!("http://127.0.0.1:{port}/"), false)
            .await
            .unwrap_err()
            .to_string();
        assert!(e.contains("blocked"), "{e}");
        let e = fetch("http://localhost/", false)
            .await
            .unwrap_err()
            .to_string();
        assert!(e.contains("blocked"), "{e}");
        assert!(fetch("file:///etc/passwd", true).await.is_err());
        assert!(fetch("http://user:pw@example.com/", true).await.is_err());
    }

    #[tokio::test]
    async fn fetches_text_and_html_when_private_allowed() {
        let port = serve_once("HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: 49\r\nConnection: close\r\n\r\n<title>T</title><body><p>Hello world</p></body>   ").await;
        let f = fetch(&format!("http://127.0.0.1:{port}/"), true)
            .await
            .unwrap();
        assert_eq!(f.status, 200);
        assert!(f.text.contains("# T") && f.text.contains("Hello world"));
    }

    #[tokio::test]
    async fn redirect_to_a_private_address_is_blocked() {
        let port = serve_once("HTTP/1.1 302 Found\r\nLocation: http://169.254.169.254/latest/meta-data/\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").await;
        // Allow the loopback test server, but keep the real rule for the metadata address.
        let policy = |ip: IpAddr| !ip.is_loopback() && blocked(ip);
        let e = fetch_with(&format!("http://127.0.0.1:{port}/"), &policy)
            .await
            .unwrap_err()
            .to_string();
        assert!(
            e.contains("blocked") && e.contains("169.254.169.254"),
            "{e}"
        );
    }

    #[tokio::test]
    async fn redirect_loop_is_cut_off() {
        let port = serve_once("HTTP/1.1 302 Found\r\nLocation: /again\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").await;
        let e = fetch(&format!("http://127.0.0.1:{port}/"), true)
            .await
            .unwrap_err()
            .to_string();
        assert!(e.contains("too many redirects"), "{e}");
    }

    #[tokio::test]
    async fn binary_content_is_rejected() {
        let port = serve_once("HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Length: 2\r\nConnection: close\r\n\r\n\x00\x01").await;
        let e = fetch(&format!("http://127.0.0.1:{port}/"), true)
            .await
            .unwrap_err()
            .to_string();
        assert!(e.contains("not a text page"));
    }
}
