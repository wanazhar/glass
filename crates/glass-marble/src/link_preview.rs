use std::collections::HashMap;
use std::io::Read;
use std::net::{IpAddr, ToSocketAddrs};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

const MAX_BYTES: usize = 512 * 1024;
const CACHE_FOR: Duration = Duration::from_secs(24 * 60 * 60);
pub const ATTACHMENT_SCOPE: &str = "link-preview";

#[derive(Debug, Default)]
pub struct Preview {
    pub title: Option<String>,
    pub site_name: Option<String>,
    pub image_url: Option<String>,
}

static CACHE: OnceLock<Mutex<HashMap<String, (Instant, serde_json::Value)>>> = OnceLock::new();

pub fn cached(url: &str) -> Option<serde_json::Value> {
    let mut cache = CACHE.get_or_init(Default::default).lock().ok()?;
    let value = cache.get(url)?;
    if value.0.elapsed() >= CACHE_FOR {
        cache.remove(url);
        return None;
    }
    Some(value.1.clone())
}

pub fn cache(url: String, value: serde_json::Value) {
    let mut cache = CACHE
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    cache.retain(|_, value| value.0.elapsed() < CACHE_FOR);
    if cache.len() >= 1024 {
        cache.clear();
    }
    cache.insert(url, (Instant::now(), value));
}

pub fn fetch(url: &str) -> Result<Preview, String> {
    let parsed = parse_url(url)?;
    let (body, content_type) = request(&parsed)?;
    if !content_type
        .as_deref()
        .is_some_and(|value| value.to_ascii_lowercase().starts_with("text/html"))
    {
        return Err("Preview URL did not return HTML".into());
    }
    let html = std::str::from_utf8(&body).map_err(|_| "Preview HTML was not UTF-8")?;
    let (title, site_name, image) = metadata(html);
    let site_name = site_name.or_else(|| parsed.host_str().map(str::to_owned));
    let image_url = image
        .and_then(|value| parsed.join(&value).ok())
        .filter(|image| image.scheme() == "https" && image.username().is_empty())
        .map(|image| image.to_string());
    Ok(Preview {
        title,
        site_name,
        image_url,
    })
}

pub fn fetch_image(url: &str) -> Result<(String, Vec<u8>), String> {
    let parsed = parse_url(url)?;
    let (bytes, content_type) = request(&parsed)?;
    let media_type = content_type
        .as_deref()
        .unwrap_or_default()
        .split(';')
        .next()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    if !matches!(
        media_type.as_str(),
        "image/png" | "image/jpeg" | "image/gif" | "image/webp"
    ) {
        return Err("Preview image had an unsupported media type".into());
    }
    Ok((media_type, bytes))
}

fn parse_url(value: &str) -> Result<url::Url, String> {
    let url = url::Url::parse(value).map_err(|_| "Preview URL is invalid")?;
    if url.scheme() != "https" || !url.username().is_empty() || url.password().is_some() {
        return Err("Only public HTTPS preview URLs are allowed".into());
    }
    Ok(url)
}

fn request(url: &url::Url) -> Result<(Vec<u8>, Option<String>), String> {
    let host = url.host_str().ok_or("Preview URL has no host")?;
    let port = url
        .port_or_known_default()
        .ok_or("Preview URL has no port")?;
    let addresses: Vec<_> = (host, port)
        .to_socket_addrs()
        .map_err(|_| "Preview host could not be resolved")?
        .collect();
    if addresses.is_empty() || addresses.iter().any(|address| !public_ip(address.ip())) {
        return Err("Preview host resolves to a private or local address".into());
    }
    let client = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(5))
        .redirect(reqwest::redirect::Policy::none())
        .resolve_to_addrs(host, &addresses)
        .build()
        .map_err(|_| "Preview client could not be created")?;
    let mut response = client
        .get(url.as_str())
        .header(reqwest::header::ACCEPT, "text/html,image/*;q=0.8")
        .send()
        .map_err(|_| "Preview request failed")?;
    if !response.status().is_success() {
        return Err("Preview request returned an unsuccessful status".into());
    }
    let content_type = response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned);
    let mut bytes = Vec::new();
    response
        .by_ref()
        .take((MAX_BYTES + 1) as u64)
        .read_to_end(&mut bytes)
        .map_err(|_| "Preview response could not be read")?;
    if bytes.len() > MAX_BYTES {
        return Err("Preview response exceeded 512 KB".into());
    }
    Ok((bytes, content_type))
}

fn public_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => {
            let octets = ip.octets();
            !(ip.is_private()
                || ip.is_loopback()
                || ip.is_link_local()
                || ip.is_multicast()
                || ip.is_broadcast()
                || octets[0] == 0
                || (octets[0] == 100 && (64..=127).contains(&octets[1]))
                || (octets[0] == 192 && octets[1] == 0)
                || (octets[0] == 198 && (octets[1] == 18 || octets[1] == 19)))
        }
        IpAddr::V6(ip) => {
            let octets = ip.octets();
            !ip.is_unspecified()
                && !ip.is_loopback()
                && !ip.is_unique_local()
                && !ip.is_unicast_link_local()
                && !ip.is_multicast()
                && octets[0] & 0xe0 == 0x20
        }
    }
}

fn metadata(html: &str) -> (Option<String>, Option<String>, Option<String>) {
    let lower_html = html.to_ascii_lowercase();
    let mut title = lower_html.find("<title").and_then(|start| {
        let open_end = html[start..].find('>')? + start + 1;
        let close = lower_html[open_end..].find("</title>")? + open_end;
        clean_text(&html[open_end..close])
    });
    let mut site_name = None;
    let mut image = None;
    for fragment in html.split('<').skip(1) {
        let Some((tag, _)) = fragment.split_once('>') else {
            continue;
        };
        let lower = tag.to_ascii_lowercase();
        if lower.starts_with("meta ") || lower.starts_with("meta\t") {
            let key = attribute(tag, "property")
                .or_else(|| attribute(tag, "name"))
                .unwrap_or_default()
                .to_ascii_lowercase();
            let content = attribute(tag, "content");
            match (key.as_str(), content) {
                ("og:title" | "twitter:title", Some(value)) if title.is_none() => {
                    title = clean_text(&value);
                }
                ("og:site_name", Some(value)) if site_name.is_none() => {
                    site_name = clean_text(&value);
                }
                ("og:image" | "twitter:image", Some(value)) if image.is_none() => {
                    image = clean_text(&value);
                }
                _ => {}
            }
        }
    }
    (title, site_name, image)
}

fn attribute(tag: &str, wanted: &str) -> Option<String> {
    let bytes = tag.as_bytes();
    let mut index = 0;
    while index < bytes.len() {
        while index < bytes.len() && bytes[index].is_ascii_whitespace() {
            index += 1;
        }
        let start = index;
        while index < bytes.len()
            && !bytes[index].is_ascii_whitespace()
            && bytes[index] != b'='
            && bytes[index] != b'/'
        {
            index += 1;
        }
        if start == index {
            index += 1;
            continue;
        }
        let key = tag[start..index].to_ascii_lowercase();
        while index < bytes.len() && bytes[index].is_ascii_whitespace() {
            index += 1;
        }
        if bytes.get(index) != Some(&b'=') {
            index = start + key.len();
            continue;
        }
        index += 1;
        while index < bytes.len() && bytes[index].is_ascii_whitespace() {
            index += 1;
        }
        if index >= bytes.len() {
            return None;
        }
        let quote = bytes[index];
        let (start, end) = if quote == b'\'' || quote == b'"' {
            index += 1;
            let start = index;
            while index < bytes.len() && bytes[index] != quote {
                index += 1;
            }
            (start, index)
        } else {
            let start = index;
            while index < bytes.len() && !bytes[index].is_ascii_whitespace() && bytes[index] != b'>'
            {
                index += 1;
            }
            (start, index)
        };
        if key == wanted {
            return Some(tag[start..end].to_string());
        }
        index = end.saturating_add(1);
    }
    None
}

fn clean_text(value: &str) -> Option<String> {
    let value = value
        .replace("&amp;", "&")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&lt;", "<")
        .replace("&gt;", ">");
    let value = value.trim();
    (!value.is_empty()).then(|| value.chars().take(500).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_https_and_public_addresses_are_accepted() {
        assert!(parse_url("http://example.com").is_err());
        assert!(!public_ip("127.0.0.1".parse().unwrap()));
        assert!(!public_ip("192.168.1.5".parse().unwrap()));
        assert!(!public_ip("::1".parse().unwrap()));
        assert!(public_ip("8.8.8.8".parse().unwrap()));
    }

    #[test]
    fn parses_open_graph_metadata_and_title() {
        let (title, site, image) = metadata(
            r#"<meta property="og:title" content="Page &amp; title"><meta property='og:site_name' content='Example'><meta property="og:image" content="/image.png">"#,
        );
        assert_eq!(title.as_deref(), Some("Page & title"));
        assert_eq!(site.as_deref(), Some("Example"));
        assert_eq!(image.as_deref(), Some("/image.png"));
    }
}
