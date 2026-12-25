//! 업로드 (FR-CAP-080–083). 사용자가 등록한 대상으로만 보낸다.
//!
//! 요청은 선언으로만 만든다: `{secret}`, `{name}`, `{date}` 치환이 전부이고 조건·반복·스크립트가 없다.
//! 비밀은 이 함수가 도는 동안만 메모리에 있고 오류 문구에 넣지 않는다.

use std::io::Read;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use chrono::{DateTime, Utc};
use hmac::{Hmac, Mac};
use sha2::{Digest, Sha256};

use crate::config::Target;

/// 진행률과 취소.
#[derive(Debug, Default)]
pub struct Progress {
    pub sent: AtomicU64,
    pub total: AtomicU64,
    pub cancelled: AtomicBool,
}

impl Progress {
    pub fn fraction(&self) -> f32 {
        let t = self.total.load(Ordering::Relaxed);
        if t == 0 { 0.0 } else { (self.sent.load(Ordering::Relaxed) as f32 / t as f32).min(1.0) }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum UploadError {
    Cancelled,
    /// 대상 정의가 틀렸다. 값은 필드 이름.
    BadTarget(&'static str),
    /// 비밀 저장소에 항목이 없다.
    NoSecret,
    /// 연결하지 못했다.
    Network,
    /// 서버가 거절했다. 본문 앞부분은 사용자에게만 보인다.
    Status(u16, String),
    /// 올라갔지만 응답에서 링크를 찾지 못했다.
    NoLink(String),
}

pub struct Item<'a> {
    pub name: &'a str,
    pub mime: &'a str,
    pub bytes: Arc<Vec<u8>>,
}

struct Body {
    data: Arc<Vec<u8>>,
    at: usize,
    progress: Arc<Progress>,
}

impl Read for Body {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if self.progress.cancelled.load(Ordering::Relaxed) {
            return Err(std::io::Error::other("cancelled"));
        }
        let n = buf.len().min(self.data.len() - self.at).min(64 * 1024);
        buf[..n].copy_from_slice(&self.data[self.at..self.at + n]);
        self.at += n;
        self.progress.sent.store(self.at as u64, Ordering::Relaxed);
        Ok(n)
    }
}

/// 승인 여부를 가르는 값 (T-09). 보내는 곳과 방식이 바뀌면 달라진다.
pub fn fingerprint(t: &Target) -> String {
    hex(&Sha256::digest(serde_json::to_vec(t).unwrap_or_default()))
}

/// 사용자에게 보일 목적지.
pub fn host(t: &Target) -> String {
    let u = if t.kind == "s3" { &t.endpoint } else { &t.url };
    let rest = u.split_once("://").map_or(u.as_str(), |p| p.1);
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    authority.rsplit('@').next().unwrap_or("").to_string()
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|v| format!("{v:02x}")).collect()
}

/// 경로 조각에 안전하지 않은 문자를 모두 바꾼다. `keep_slash`면 `/`는 둔다.
pub fn encode(s: &str, keep_slash: bool) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-._~".contains(&b) || (keep_slash && b == b'/') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// 한 번만 훑어 치환한다: 값 안의 `{…}`는 다시 치환하지 않는다.
fn fill(t: &str, get: &dyn Fn(&str) -> Option<String>) -> String {
    let mut out = String::new();
    let mut rest = t;
    while let Some(i) = rest.find('{') {
        out.push_str(&rest[..i]);
        rest = &rest[i..];
        let hit = rest.find('}').and_then(|e| get(&rest[1..e]).map(|v| (e, v)));
        match hit {
            Some((e, v)) => {
                out.push_str(&v);
                rest = &rest[e + 1..];
            }
            None => {
                out.push('{');
                rest = &rest[1..];
            }
        }
    }
    out + rest
}

/// 암호화되지 않은 연결은 이 기기 안에서만 허용한다.
fn check_url(u: &str, field: &'static str) -> Result<(), UploadError> {
    let uri: ureq::http::Uri = u.parse().map_err(|_| UploadError::BadTarget(field))?;
    let host = uri.host().ok_or(UploadError::BadTarget(field))?;
    match uri.scheme_str() {
        Some("https") => Ok(()),
        Some("http") if matches!(host, "localhost" | "127.0.0.1" | "[::1]") => Ok(()),
        _ => Err(UploadError::BadTarget(field)),
    }
}

fn mac(key: &[u8], data: &str) -> Vec<u8> {
    let mut m = <Hmac<Sha256> as Mac>::new_from_slice(key).expect("HMAC은 모든 키 길이를 받는다");
    m.update(data.as_bytes());
    m.finalize().into_bytes().to_vec()
}

/// AWS 서명 v4의 `Authorization` 값. `headers`는 이름이 소문자이고 정렬돼 있어야 한다.
#[allow(clippy::too_many_arguments)]
fn sigv4(
    method: &str,
    path: &str,
    query: &str,
    headers: &[(&str, &str)],
    payload_hash: &str,
    region: &str,
    amz_date: &str,
    key: (&str, &str),
) -> String {
    let signed = headers.iter().map(|h| h.0).collect::<Vec<_>>().join(";");
    let canon: String = headers.iter().map(|(k, v)| format!("{k}:{}\n", v.trim())).collect();
    let req = format!("{method}\n{path}\n{query}\n{canon}\n{signed}\n{payload_hash}");
    let day = &amz_date[..8];
    let scope = format!("{day}/{region}/s3/aws4_request");
    let to_sign = format!("AWS4-HMAC-SHA256\n{amz_date}\n{scope}\n{}", hex(&Sha256::digest(req.as_bytes())));
    let k = mac(format!("AWS4{}", key.1).as_bytes(), day);
    let k = mac(&mac(&mac(&k, region), "s3"), "aws4_request");
    format!(
        "AWS4-HMAC-SHA256 Credential={}/{scope},SignedHeaders={signed},Signature={}",
        key.0,
        hex(&mac(&k, &to_sign))
    )
}

fn base64(b: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for c in b.chunks(3) {
        let n =
            (u32::from(c[0]) << 16) | (u32::from(*c.get(1).unwrap_or(&0)) << 8) | u32::from(*c.get(2).unwrap_or(&0));
        for i in 0..4 {
            out.push(if i <= c.len() { T[(n >> (18 - 6 * i)) as usize & 63] as char } else { '=' });
        }
    }
    out
}

struct Request {
    method: &'static str,
    url: String,
    headers: Vec<(String, String)>,
    body: Arc<Vec<u8>>,
    /// 응답과 상관없이 쓸 링크.
    link: Option<String>,
}

fn build(t: &Target, item: &Item<'_>, secret: Option<&str>, now: DateTime<Utc>) -> Result<Request, UploadError> {
    let date = now.format("%Y-%m-%d").to_string();
    let plain = |k: &str| match k {
        "name" => Some(item.name.to_string()),
        "date" => Some(date.clone()),
        _ => None,
    };
    let encoded = |k: &str| plain(k).map(|v| encode(&v, false));
    let or = |s: &str, d: &str| if s.is_empty() { d.to_string() } else { s.to_string() };
    match t.kind.as_str() {
        "s3" => {
            check_url(&t.endpoint, "endpoint")?;
            if t.bucket.is_empty() {
                return Err(UploadError::BadTarget("bucket"));
            }
            let (id, key) =
                secret.ok_or(UploadError::NoSecret)?.split_once(':').ok_or(UploadError::BadTarget("secret"))?;
            let region = or(&t.region, "us-east-1");
            let object = fill(&or(&t.key_template, "{date}/{name}"), &plain);
            let path = format!("/{}/{}", encode(&t.bucket, false), encode(object.trim_start_matches('/'), true));
            let hash = hex(&Sha256::digest(&*item.bytes));
            let amz = now.format("%Y%m%dT%H%M%SZ").to_string();
            let h = host(t);
            let headers =
                [("content-type", item.mime), ("host", &h), ("x-amz-content-sha256", &hash), ("x-amz-date", &amz)];
            let auth = sigv4("PUT", &path, "", &headers, &hash, &region, &amz, (id.trim(), key.trim()));
            let url = format!("{}{path}", t.endpoint.trim_end_matches('/'));
            let link = if t.url_template.is_empty() {
                url.clone()
            } else {
                fill(&t.url_template, &|k| match k {
                    "key" => Some(encode(object.trim_start_matches('/'), true)),
                    _ => encoded(k),
                })
            };
            let mut out: Vec<(String, String)> =
                headers.iter().filter(|h| h.0 != "host").map(|(k, v)| (k.to_string(), v.to_string())).collect();
            out.push(("authorization".into(), auth));
            Ok(Request { method: "PUT", url, headers: out, body: item.bytes.clone(), link: Some(link) })
        }
        "webdav" => {
            check_url(&t.url, "url")?;
            let path = fill(&or(&t.path_template, "{name}"), &encoded);
            let url = format!("{}/{}", t.url.trim_end_matches('/'), path.trim_start_matches('/'));
            check_url(&url, "path_template")?;
            let mut headers = vec![("content-type".to_string(), item.mime.to_string())];
            if let Some(s) = secret {
                headers.push(("authorization".into(), format!("Basic {}", base64(s.trim().as_bytes()))));
            }
            let link = if t.url_template.is_empty() { url.clone() } else { fill(&t.url_template, &encoded) };
            Ok(Request { method: "PUT", url, headers, body: item.bytes.clone(), link: Some(link) })
        }
        _ => {
            let uses_secret = t.url.contains("{secret}") || t.headers.values().any(|v| v.contains("{secret}"));
            if uses_secret && secret.is_none() {
                return Err(UploadError::NoSecret);
            }
            let s = secret.unwrap_or("").trim();
            let url = fill(&t.url, &|k| if k == "secret" { Some(encode(s, false)) } else { encoded(k) });
            check_url(&url, "url")?;
            // 치환한 값이 목적지를 바꾸면 안 된다.
            if host(&Target { url: url.clone(), kind: "http".into(), ..Default::default() }) != host(t) {
                return Err(UploadError::BadTarget("url"));
            }
            let mut headers: Vec<(String, String)> = t
                .headers
                .iter()
                .map(|(k, v)| (k.clone(), fill(v, &|k| if k == "secret" { Some(s.to_string()) } else { encoded(k) })))
                .collect();
            let body = if t.body == "binary" {
                headers.push(("content-type".into(), item.mime.into()));
                item.bytes.clone()
            } else {
                let boundary = format!("x-{:032x}", rand::random::<u128>());
                headers.push(("content-type".into(), format!("multipart/form-data; boundary={boundary}")));
                let quote = |s: &str| s.replace('"', "%22").replace(['\r', '\n'], "_");
                let mut b = format!(
                    "--{boundary}\r\nContent-Disposition: form-data; name=\"{}\"; filename=\"{}\"\r\nContent-Type: {}\r\n\r\n",
                    quote(&or(&t.file_field, "file")),
                    quote(item.name),
                    item.mime
                )
                .into_bytes();
                b.extend_from_slice(&item.bytes);
                b.extend(format!("\r\n--{boundary}--\r\n").into_bytes());
                Arc::new(b)
            };
            let method = match t.method.as_str() {
                "" | "POST" => "POST",
                "PUT" => "PUT",
                _ => return Err(UploadError::BadTarget("method")),
            };
            Ok(Request { method, url, headers, body, link: None })
        }
    }
}

fn is_link(s: &str) -> bool {
    s.parse::<ureq::http::Uri>()
        .is_ok_and(|u| matches!(u.scheme_str(), Some("http" | "https")) && u.host().is_some_and(|h| !h.is_empty()))
}

/// 응답에서 링크를 꺼낸다. http(s) 주소가 아니면 링크로 보지 않는다.
pub fn extract(rule: &str, header: &dyn Fn(&str) -> Option<String>, body: &str) -> Option<String> {
    let v = match rule.split_once(':') {
        Some(("json", p)) => serde_json::from_str::<serde_json::Value>(body).ok()?.pointer(p)?.as_str()?.to_string(),
        Some(("header", n)) => header(n.trim())?,
        Some(("regex", p)) => {
            let c = regex::RegexBuilder::new(p).size_limit(1 << 20).build().ok()?;
            let c = c.captures(body)?;
            c.get(1).or_else(|| c.get(0))?.as_str().to_string()
        }
        _ => body.to_string(),
    };
    let v = v.trim().to_string();
    is_link(&v).then_some(v)
}

/// 올리고 링크를 돌려준다. 블로킹이다.
pub fn upload(
    t: &Target,
    item: &Item<'_>,
    secret: Option<&str>,
    progress: &Arc<Progress>,
) -> Result<String, UploadError> {
    let r = build(t, item, secret, Utc::now())?;
    progress.total.store(r.body.len() as u64, Ordering::Relaxed);
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .tls_config(ureq::tls::TlsConfig::builder().provider(ureq::tls::TlsProvider::NativeTls).build())
        // 다른 곳으로 넘기면 자격 증명과 이미지가 등록하지 않은 서버로 간다.
        .max_redirects(0)
        .http_status_as_error(false)
        .timeout_connect(Some(Duration::from_secs(15)))
        .timeout_recv_response(Some(Duration::from_secs(60)))
        .user_agent("x-capture")
        .build()
        .into();
    let mut req = ureq::http::Request::builder().method(r.method).uri(&r.url);
    for (k, v) in &r.headers {
        req = req.header(k, v);
    }
    let len = r.body.len();
    let body = Body { data: r.body, at: 0, progress: progress.clone() };
    let req = req
        .header("content-length", len)
        .body(ureq::SendBody::from_owned_reader(body))
        .map_err(|_| UploadError::BadTarget("headers"))?;
    let res = agent.run(req);
    if progress.cancelled.load(Ordering::Relaxed) {
        return Err(UploadError::Cancelled);
    }
    let mut res = res.map_err(|_| UploadError::Network)?;
    let status = res.status().as_u16();
    let text = {
        let mut b = Vec::new();
        let _ = res.body_mut().as_reader().take(1 << 20).read_to_end(&mut b);
        String::from_utf8_lossy(&b).into_owned()
    };
    let head = || text.trim().chars().take(200).collect::<String>();
    if !(200..300).contains(&status) {
        return Err(UploadError::Status(status, head()));
    }
    if let Some(l) = r.link {
        return Ok(l);
    }
    let headers = res.headers();
    extract(&t.response_url, &|n| headers.get(n)?.to_str().ok().map(String::from), &text)
        .ok_or_else(|| UploadError::NoLink(head()))
}

#[cfg(test)]
mod tests {
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;

    use chrono::TimeZone;
    use proptest::prelude::*;

    use super::*;

    struct Seen {
        line: String,
        headers: Vec<(String, String)>,
        body: Vec<u8>,
    }

    impl Seen {
        fn header(&self, k: &str) -> &str {
            self.headers.iter().find(|h| h.0 == k).map_or("", |h| h.1.as_str())
        }
    }

    /// 요청 하나를 받고 정해 둔 응답을 주는 로컬 서버.
    fn serve(response: &'static str) -> (String, std::thread::JoinHandle<Seen>) {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://127.0.0.1:{}", l.local_addr().unwrap().port());
        let h = std::thread::spawn(move || {
            let (mut s, _) = l.accept().unwrap();
            let mut r = BufReader::new(s.try_clone().unwrap());
            let mut line = String::new();
            r.read_line(&mut line).unwrap();
            let mut headers = Vec::new();
            loop {
                let mut h = String::new();
                r.read_line(&mut h).unwrap();
                let Some((k, v)) = h.trim().split_once(':') else { break };
                headers.push((k.to_ascii_lowercase(), v.trim().to_string()));
            }
            let len = headers.iter().find(|h| h.0 == "content-length").unwrap().1.parse().unwrap();
            let mut body = vec![0; len];
            r.read_exact(&mut body).unwrap();
            s.write_all(response.as_bytes()).unwrap();
            Seen { line, headers, body }
        });
        (url, h)
    }

    fn item(name: &str) -> Item<'_> {
        Item { name, mime: "image/png", bytes: Arc::new(b"PNGDATA".to_vec()) }
    }

    fn http(url: &str) -> Target {
        Target {
            id: "t".into(),
            kind: "http".into(),
            url: format!("{url}/up?n={{name}}"),
            headers: [("Authorization".to_string(), "Bearer {secret}".to_string())].into(),
            response_url: "json:/data/link".into(),
            ..Default::default()
        }
    }

    #[test]
    fn fr_cap_081_multipart_post_and_json_link() {
        let (url, h) =
            serve("HTTP/1.1 200 OK\r\nContent-Length: 41\r\n\r\n{\"data\":{\"link\":\"https://img.example/a\"}}");
        let p = Arc::new(Progress::default());
        let link = upload(&http(&url), &item("한 글.png"), Some("tok"), &p).unwrap();
        assert_eq!(link, "https://img.example/a");
        assert_eq!(p.fraction(), 1.0);
        let s = h.join().unwrap();
        assert!(s.line.starts_with("POST /up?n=%ED%95%9C%20%EA%B8%80.png "), "{}", s.line);
        assert_eq!(s.header("authorization"), "Bearer tok");
        assert!(s.header("content-type").starts_with("multipart/form-data; boundary="));
        let body = String::from_utf8(s.body).unwrap();
        assert!(body.contains("name=\"file\"; filename=\"한 글.png\"") && body.contains("\r\n\r\nPNGDATA\r\n--"));
    }

    #[test]
    fn fr_cap_081_binary_put_with_header_link() {
        let (url, h) = serve("HTTP/1.1 201 Created\r\nLocation: https://x.example/1\r\nContent-Length: 0\r\n\r\n");
        let t = Target {
            method: "PUT".into(),
            body: "binary".into(),
            response_url: "header:Location".into(),
            ..http(&url)
        };
        assert_eq!(upload(&t, &item("a.png"), Some("s"), &Arc::default()).unwrap(), "https://x.example/1");
        let s = h.join().unwrap();
        assert!(s.line.starts_with("PUT "));
        assert_eq!((s.header("content-type"), s.body.as_slice()), ("image/png", &b"PNGDATA"[..]));
    }

    #[test]
    fn fr_cap_080_webdav_put() {
        let (url, h) = serve("HTTP/1.1 201 Created\r\nContent-Length: 0\r\n\r\n");
        let t = Target {
            kind: "webdav".into(),
            url: format!("{url}/dav/"),
            path_template: "shots/{date}-{name}".into(),
            url_template: "https://pub.example/{name}".into(),
            ..Default::default()
        };
        assert_eq!(
            upload(&t, &item("a b.png"), Some("me:pw"), &Arc::default()).unwrap(),
            "https://pub.example/a%20b.png"
        );
        let s = h.join().unwrap();
        assert!(s.line.starts_with("PUT /dav/shots/20") && s.line.contains("-a%20b.png "), "{}", s.line);
        assert_eq!(s.header("authorization"), "Basic bWU6cHc=");
    }

    #[test]
    fn fr_cap_080_s3_put_is_signed() {
        let (url, h) = serve("HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n");
        let t = Target {
            kind: "s3".into(),
            endpoint: url.clone(),
            bucket: "shots".into(),
            region: "ap-northeast-2".into(),
            key_template: "a/{name}".into(),
            ..Default::default()
        };
        assert_eq!(upload(&t, &item("x.png"), Some("AK:SK"), &Arc::default()).unwrap(), format!("{url}/shots/a/x.png"));
        let s = h.join().unwrap();
        assert!(s.line.starts_with("PUT /shots/a/x.png "));
        assert_eq!(s.header("x-amz-content-sha256"), hex(&Sha256::digest(b"PNGDATA")));
        // 받은 요청만으로 서명을 다시 계산해 맞춰 본다.
        let amz = s.header("x-amz-date");
        let headers = [
            ("content-type", "image/png"),
            ("host", s.header("host")),
            ("x-amz-content-sha256", s.header("x-amz-content-sha256")),
            ("x-amz-date", amz),
        ];
        let want = sigv4("PUT", "/shots/a/x.png", "", &headers, headers[2].1, "ap-northeast-2", amz, ("AK", "SK"));
        assert_eq!(s.header("authorization"), want);
    }

    #[test]
    fn sigv4_matches_the_published_example() {
        // AWS 문서의 "GET Object" 예시 (Signature Version 4, Authorization 헤더).
        let empty = hex(&Sha256::digest(b""));
        let got = sigv4(
            "GET",
            "/test.txt",
            "",
            &[
                ("host", "examplebucket.s3.amazonaws.com"),
                ("range", "bytes=0-9"),
                ("x-amz-content-sha256", &empty),
                ("x-amz-date", "20130524T000000Z"),
            ],
            &empty,
            "us-east-1",
            "20130524T000000Z",
            ("AKIAIOSFODNN7EXAMPLE", "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY"),
        );
        assert!(got.ends_with("Signature=f0e8bdb87c964420e857bd35b5d6ed310bd44f0170aba48dd91039c6036bdb41"), "{got}");
    }

    #[test]
    fn fr_cap_082_failures_keep_the_reason() {
        let (url, h) = serve("HTTP/1.1 403 Forbidden\r\nContent-Length: 4\r\n\r\nnope");
        assert_eq!(
            upload(&http(&url), &item("a"), Some("s"), &Arc::default()),
            Err(UploadError::Status(403, "nope".into()))
        );
        h.join().unwrap();
        let (url, h) = serve("HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nhi");
        assert_eq!(upload(&http(&url), &item("a"), Some("s"), &Arc::default()), Err(UploadError::NoLink("hi".into())));
        h.join().unwrap();
        // 다른 곳으로 넘기는 응답은 따라가지 않는다.
        let (url, h) = serve("HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1:1/\r\nContent-Length: 0\r\n\r\n");
        assert!(matches!(
            upload(&http(&url), &item("a"), Some("s"), &Arc::default()),
            Err(UploadError::Status(302, _))
        ));
        h.join().unwrap();
        let p = Arc::new(Progress::default());
        p.cancelled.store(true, Ordering::Relaxed);
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://127.0.0.1:{}", l.local_addr().unwrap().port());
        assert_eq!(upload(&http(&url), &item("a"), Some("s"), &p), Err(UploadError::Cancelled));
    }

    #[test]
    fn targets_are_checked_before_sending() {
        let now = Utc.with_ymd_and_hms(2026, 1, 2, 3, 4, 5).unwrap();
        let b = |t: &Target, s: Option<&str>| build(t, &item("a"), s, now).err();
        assert_eq!(b(&http("http://img.example.com"), Some("s")), Some(UploadError::BadTarget("url")), "평문 금지");
        assert_eq!(b(&http("https://img.example.com"), None), Some(UploadError::NoSecret));
        let t = Target { url: "https://a{name}.example.com/".into(), ..http("") };
        assert_eq!(b(&t, Some("s")), Some(UploadError::BadTarget("url")), "이름이 목적지를 바꿀 수 없다");
        let t = Target { method: "DELETE".into(), ..http("https://a") };
        assert_eq!(b(&t, Some("s")), Some(UploadError::BadTarget("method")));
    }

    #[test]
    fn fr_cap_081_link_rules() {
        let none = |_: &str| None;
        assert_eq!(extract("regex:url=(\\S+)", &none, "x url=https://a/b y").as_deref(), Some("https://a/b"));
        assert_eq!(extract("body", &none, " https://a/b\n").as_deref(), Some("https://a/b"));
        assert_eq!(extract("body", &none, "javascript:alert(1)"), None);
        assert_eq!(extract("json:/x", &none, "not json"), None);
        assert_eq!(extract("regex:(", &none, "https://a"), None);
    }

    #[test]
    fn changed_target_needs_a_new_approval() {
        let a = http("https://a");
        assert_eq!(fingerprint(&a), fingerprint(&a.clone()));
        assert_ne!(fingerprint(&a), fingerprint(&http("https://b")));
        assert_eq!(host(&http("https://u:p@h.example:8443")), "h.example:8443");
    }

    proptest! {
        #[test]
        fn names_never_escape_the_url(name in any::<String>()) {
            let e = encode(&name, false);
            prop_assert!(e.bytes().all(|b| b.is_ascii_alphanumeric() || b"-._~%".contains(&b)));
        }
        #[test]
        fn extract_never_panics(rule in any::<String>(), body in any::<String>()) {
            let _ = extract(&rule, &|_| None, &body);
        }
    }
}
